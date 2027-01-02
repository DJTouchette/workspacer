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
//! read, [`PEER_READS`]), a launch that resumes (`launch.spawn
//! {resumeSessionId}`) or forks (`launch.fork {sessionId}`) one of its
//! conversations, a threshold watch (`fleet.notifyWhen`) whose
//! notification would be delivered into one, and an agent-written handoff
//! brief (`launch.handoffAgentBrief`), which sends the session a hub-written
//! turn asking it to write the brief. So is showing or driving its browser.
//! (`launch.handoffBrief` and
//! `launch.handoffSummaryBrief` stay open: they only read the conversation,
//! as the feed already lets a Peer, and write a brief file under
//! `~/.workspacer/handoffs/`; nothing is sent to the session or changed in
//! its state.) The broker applies [`check`]
//! to every unqualified call a federated caller makes, before the handler
//! runs; `sessions.sendMessage` and the spawn coordinator check again where
//! they act. (`lookout.open`, `.close` and `.briefing` refuse a Peer in
//! their own handlers.)
//!
//! "The Lookout's conversations": the current one, any a reset replaced
//! (resumed or not), and any session whose launch record is marked
//! `lookout` (read from the record itself, and from the row as the hub
//! lists it, with the lifecycle's metadata: the engine's raw row never
//! carries the mark).
use super::{
    fleet_hooks::{FleetHooks, LookoutObserver},
    snapshots::RowLookup,
};
use crate::services::launch::agent_lifecycle::Lifecycle;
use anyhow::{Result, anyhow};
use serde_json::Value;
use std::sync::Arc;
use workspacer_kernel::methods;

/// Session methods a Peer may still call on a Lookout conversation: they
/// only read it (the `sessions.*` feed already reaches a Peer). Any other
/// `sessions.*` method, including one added later, is refused there.
pub(crate) const PEER_READS: [&str; 21] = [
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
    methods::SESSIONS_FIND,
    methods::SESSIONS_CHANGED_FILES,
    methods::SESSIONS_KEPT,
    methods::SESSIONS_ORPHANS,
    methods::SESSIONS_FOR_DIRECTORY,
    methods::SESSIONS_OUTSIDE,
    methods::SESSIONS_CHAT_IMPORT,
];

/// Whether a federated caller's `method` is held to [`check`].
pub(crate) fn guards(method: &str) -> bool {
    matches!(
        method,
        methods::LAUNCH_SPAWN
            | methods::LAUNCH_FORK
            | methods::FLEET_NOTIFY_WHEN
            | methods::LAUNCH_HANDOFF_AGENT_BRIEF
            | methods::BROWSER_WATCH
            | methods::BROWSER_NAVIGATE
            | methods::BROWSER_INPUT
    ) || (method.starts_with("sessions.") && !PEER_READS.contains(&method))
}

/// How the guard reads a session: its row as the hub lists it (the
/// engine's row with every context's host metadata, `lookup`), and its
/// launch record (`lifecycle`), which outlives the row.
#[derive(Clone)]
pub(crate) struct Reader {
    pub(crate) lookup: RowLookup,
    pub(crate) lifecycle: Option<Arc<Lifecycle>>,
}

impl Reader {
    /// Whether the session was launched as a Lookout: its launch record's
    /// mark, or the listed row's (the lifecycle enricher copies it there).
    pub(crate) fn marked(&self, id: &str) -> bool {
        self.lifecycle
            .as_ref()
            .and_then(|lifecycle| lifecycle.record(id))
            .is_some_and(|record| record.metadata["lookout"] == true)
            || (self.lookup)(id).is_some_and(|row| row["lookout"] == true)
    }

    /// The session's parent, as the hub lists it.
    fn parent(&self, id: &str) -> Option<String> {
        (self.lookup)(id).and_then(|row| row["parentSessionId"].as_str().map(str::to_owned))
    }
}

/// The session ids a guarded `method` would act on, or deliver into.
fn targets(method: &str, params: &Value, reader: &Reader) -> Vec<String> {
    let keys: &[&str] = match method {
        methods::LAUNCH_SPAWN => &["resumeSessionId"],
        methods::LAUNCH_FORK | methods::LAUNCH_HANDOFF_AGENT_BRIEF => &["sessionId"],
        methods::FLEET_NOTIFY_WHEN => &["sessionId", "notifySessionId"],
        _ => &["sessionId", "fromSessionId", "toSessionId", "sessionIds"],
    };
    let mut ids = Vec::new();
    for key in keys {
        match params.get(*key) {
            Some(Value::String(id)) => ids.push(id.clone()),
            Some(Value::Array(list)) => {
                ids.extend(list.iter().filter_map(Value::as_str).map(str::to_owned));
            }
            _ => {}
        }
    }
    // A watch with no `notifySessionId` notifies the watched session's
    // parent (`fleet::thresholds`): that is where its message goes.
    if method == methods::FLEET_NOTIFY_WHEN
        && params["notifySessionId"]
            .as_str()
            .is_none_or(|id| id.trim().is_empty())
        && let Some(parent) = params["sessionId"]
            .as_str()
            .and_then(|id| reader.parent(id.trim()))
    {
        ids.push(parent);
    }
    ids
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

/// The refusal a Peer gets, pointing it at `lookout.tell`. The user may
/// read it too (an older client of theirs that still offers controls on a
/// linked machine's assistant), so it starts in plain words; the
/// `{method}:` prefix and "use lookout.tell" stay for callers that match
/// on them.
pub(crate) fn refusal(method: &str) -> anyhow::Error {
    anyhow!(
        "{method}: this hub's assistant can't be controlled from another hub (a Peer hub may not reach this hub's Lookout); talk to it on this machine, or have your assistant use lookout.tell (tell_peer_lookout)"
    )
}

/// A federated caller's `method` with `params`: refused when it would act
/// on one of the Lookout's conversations (see the module doc).
pub(crate) fn check(
    fleet: &dyn FleetHooks,
    reader: &Reader,
    method: &str,
    params: &Value,
) -> Result<()> {
    if !guards(method) {
        return Ok(());
    }
    let targets = targets(method, params, reader);
    if targets.is_empty() {
        return Ok(());
    }
    let lookout = fleet.lookout();
    for id in &targets {
        refuse(true, method, id, lookout.as_deref(), || {
            reader.marked(id.trim())
        })?;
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
    /// The hub's listing: a row marked as a Lookout (as the lifecycle
    /// enricher marks one), a worker, and a worker the Lookout is the
    /// parent of.
    fn rows() -> Reader {
        let mut rows = super::super::row::SessionRows::new();
        rows.insert(
            "marked".into(),
            json!({"sessionId":"marked","lookout":true}),
        );
        rows.insert("worker".into(), json!({"sessionId":"worker"}));
        rows.insert(
            "lookouts-child".into(),
            json!({"sessionId":"lookouts-child","parentSessionId":"lookout-now"}),
        );
        rows.insert(
            "workers-child".into(),
            json!({"sessionId":"workers-child","parentSessionId":"worker"}),
        );
        let rows = Arc::new(RwLock::new(rows));
        Reader {
            lookup: Arc::new(move |id| rows.read().unwrap().get(id).cloned()),
            lifecycle: None,
        }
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
                methods::SESSIONS_REACT,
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
            // In plain words first: the user may read it, from an older
            // client that still offers a linked machine's assistant controls.
            assert!(
                error
                    .to_string()
                    .starts_with("m: this hub's assistant can't be controlled from another hub"),
                "{error}"
            );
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
    /// An agent-written handoff brief runs a hub-written turn in the
    /// session: refused on the Lookout's conversations. The digest briefs
    /// only read the conversation (and write a file), so they stay open.
    #[test]
    fn a_peer_may_not_have_the_lookout_write_a_handoff_brief() {
        let rows = rows();
        assert!(guards(methods::LAUNCH_HANDOFF_AGENT_BRIEF));
        // Nor show or drive its browser.
        for method in crate::auth::LINKED_BROWSER {
            let params = serde_json::json!({"sessionId": "lookout-now"});
            assert_eq!(
                check(&Hooks, &rows, method, &params).is_err(),
                method != methods::BROWSER_UNWATCH,
                "{method}"
            );
        }
        assert!(!guards(methods::LAUNCH_HANDOFF_BRIEF));
        assert!(!guards(methods::LAUNCH_HANDOFF_SUMMARY_BRIEF));
        for id in ["lookout-now", "lookout-before", "marked", " marked "] {
            let error = check(
                &Hooks,
                &rows,
                methods::LAUNCH_HANDOFF_AGENT_BRIEF,
                &json!({"sessionId": id}),
            )
            .unwrap_err();
            assert!(error.to_string().contains("lookout.tell"), "{id}: {error}");
        }
        for id in ["worker", "unknown"] {
            assert!(
                check(
                    &Hooks,
                    &rows,
                    methods::LAUNCH_HANDOFF_AGENT_BRIEF,
                    &json!({"sessionId": id}),
                )
                .is_ok(),
                "{id}"
            );
        }
        // No session named: the handler reports its own error.
        assert!(
            check(
                &Hooks,
                &rows,
                methods::LAUNCH_HANDOFF_AGENT_BRIEF,
                &json!({})
            )
            .is_ok()
        );
    }

    #[test]
    fn a_peer_may_not_have_a_threshold_watch_notify_the_lookout() {
        let rows = rows();
        let notify = methods::FLEET_NOTIFY_WHEN;
        for watcher in ["lookout-now", "lookout-before", "marked"] {
            // Named as the one to notify, or as the watched session.
            let error = check(
                &Hooks,
                &rows,
                notify,
                &json!({"sessionId":"worker","notifySessionId": watcher,"tokens":1}),
            )
            .unwrap_err();
            assert!(error.to_string().contains("lookout.tell"), "{error}");
            assert!(
                check(
                    &Hooks,
                    &rows,
                    notify,
                    &json!({"sessionId": watcher,"tokens":1})
                )
                .is_err()
            );
        }
        // No `notifySessionId`: the watched session's parent is notified,
        // and that parent is the Lookout.
        assert!(
            check(
                &Hooks,
                &rows,
                notify,
                &json!({"sessionId":"lookouts-child","tokens":1})
            )
            .is_err()
        );
        assert!(
            check(
                &Hooks,
                &rows,
                notify,
                &json!({"sessionId":"lookouts-child","notifySessionId":"","tokens":1})
            )
            .is_err()
        );
        // Any other watch is the Peer's to arm.
        for params in [
            json!({"sessionId":"workers-child","tokens":1}),
            json!({"sessionId":"lookouts-child","notifySessionId":"worker","tokens":1}),
            json!({"sessionId":"worker","notifySessionId":"workers-child","tokens":1}),
        ] {
            assert!(check(&Hooks, &rows, notify, &params).is_ok(), "{params}");
        }
    }

    /// The real mark: the launch record the spawn plan writes (`lookout:
    /// true` in its metadata), which the engine's raw row never carries.
    /// A session no longer recorded as the Lookout's (a record lost, a hub
    /// that never opened one) is still refused, row listed or not.
    #[test]
    fn a_session_launched_as_a_lookout_is_one_by_its_launch_record() {
        use crate::services::launch::{
            agent_lifecycle::{LaunchEngine, LaunchPreparation, Operation},
            spawn_plan::Plan,
        };
        struct NoProcess;
        impl LaunchEngine for NoProcess {
            fn spawn<'a>(&'a self, _: &'a Plan) -> Operation<'a, Value> {
                Box::pin(async { anyhow::bail!("fixture must not launch a process") })
            }
            fn stop<'a>(&'a self, _: &'a str) -> Operation<'a, ()> {
                Box::pin(async { Ok(()) })
            }
        }
        impl LaunchPreparation for NoProcess {
            fn prepare<'a>(&'a self, _: &'a mut Plan, _: &'a str) -> Operation<'a, ()> {
                Box::pin(async { anyhow::bail!("fixture must not prepare a process") })
            }
            fn revoke<'a>(&'a self, _: &'a str, _: &'a str) -> Operation<'a, ()> {
                Box::pin(async { Ok(()) })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("launch.json");
        let record = |metadata: Value| {
            json!({"generation":"g","provider":"claude","cwd":dir.path(),"phase":"running",
                "revocationPending":false,"receipt":{},"metadata":metadata})
        };
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({
                "listed": record(json!({"lookout": true})),
                "unlisted": record(json!({"lookout": true})),
                "child": record(json!({"parentSessionId": "listed"})),
                "worker": record(json!({})),
            }))
            .unwrap(),
        )
        .unwrap();
        let lifecycle = Lifecycle::open(path, Arc::new(NoProcess), Arc::new(NoProcess)).unwrap();
        // The engine's rows: no mark on any of them.
        let mut rows = super::super::row::SessionRows::new();
        for id in ["listed", "child", "worker"] {
            rows.insert(id.into(), json!({"sessionId": id, "session_id": id}));
        }
        let rows = Arc::new(RwLock::new(rows));
        let mut enrichers = super::super::snapshots::SnapshotEnrichers::default();
        enrichers.register(lifecycle.clone());
        let reader = Reader {
            lookup: super::super::snapshots::local_lookup(rows.clone(), enrichers),
            lifecycle: Some(lifecycle.clone()),
        };
        /// No Lookout recorded at all.
        struct NoLookout;
        impl FleetHooks for NoLookout {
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
                None
            }
        }
        for id in ["listed", "unlisted"] {
            assert!(reader.marked(id), "{id}");
            for (method, params) in [
                (methods::SESSIONS_SEND_MESSAGE, json!({"sessionId": id})),
                (methods::SESSIONS_QUEUE_ADD, json!({"sessionId": id})),
                (methods::LAUNCH_FORK, json!({"sessionId": id})),
                (methods::LAUNCH_SPAWN, json!({"resumeSessionId": id})),
                (
                    methods::FLEET_NOTIFY_WHEN,
                    json!({"sessionId":"worker","notifySessionId": id}),
                ),
            ] {
                let error = check(&NoLookout, &reader, method, &params).unwrap_err();
                assert!(error.to_string().contains("lookout.tell"), "{method} {id}");
            }
        }
        // The parent a watch defaults to is read from the launch record too.
        assert!(
            check(
                &NoLookout,
                &reader,
                methods::FLEET_NOTIFY_WHEN,
                &json!({"sessionId":"child"})
            )
            .is_err()
        );
        assert!(!reader.marked("worker"));
        assert!(
            check(
                &NoLookout,
                &reader,
                methods::SESSIONS_SEND_MESSAGE,
                &json!({"sessionId":"worker"})
            )
            .is_ok()
        );
        // The raw row alone would not have said so.
        assert!(
            rows.read()
                .unwrap()
                .get("listed")
                .unwrap()
                .get("lookout")
                .is_none()
        );
    }
}
