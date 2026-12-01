//! Fleet's side of the session service: [`SessionHooks`] implements the
//! `FleetHooks` port Sessions owns (`services::sessions::fleet_hooks`).
use super::{
    fleet_messages,
    manager_replacements::{self, MessageTracker, ReplacementState, SendOutcome},
    task_store::TaskStore,
    wakes::Wakes,
    workflow_artifacts,
};
use crate::services::sessions::fleet_hooks::{
    FleetHooks, LineageGuard, ManagerLineage, TaskHistory, TrackedSend, WakeObserver, WorkflowRows,
    WorkflowSink,
};
use anyhow::Result;
use claudemon::{
    daemon::embedded::EmbeddedClient,
    session::{Delivery, MessageSender},
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// The Fleet parts this hub has, each optional as on `Services`.
#[derive(Default)]
pub(crate) struct SessionHooks {
    pub tasks: Option<Arc<TaskStore>>,
    pub wakes: Option<Arc<Wakes>>,
    pub lineage: Option<Arc<Lineage>>,
    pub artifacts: Option<Arc<workflow_artifacts::Service>>,
}

/// Replacement state with the tracker that delivers through it; a configured
/// hub opens both together (`Services::build`).
pub(crate) struct Lineage {
    pub state: Arc<ReplacementState>,
    pub tracker: Arc<MessageTracker>,
}

impl FleetHooks for SessionHooks {
    fn task_history(&self) -> Option<Arc<dyn TaskHistory>> {
        self.tasks
            .clone()
            .map(|tasks| tasks as Arc<dyn TaskHistory>)
    }
    fn wakes(&self) -> Option<Arc<dyn WakeObserver>> {
        self.wakes
            .clone()
            .map(|wakes| wakes as Arc<dyn WakeObserver>)
    }
    fn lineage(&self) -> Option<Arc<dyn ManagerLineage>> {
        self.lineage
            .clone()
            .map(|lineage| lineage as Arc<dyn ManagerLineage>)
    }
    fn workflow_artifacts(&self) -> Option<Arc<dyn WorkflowRows>> {
        self.artifacts
            .clone()
            .map(|artifacts| artifacts as Arc<dyn WorkflowRows>)
    }
    fn sender_header(&self, from: &str, label: &str) -> String {
        fleet_messages::sender_header(from, label)
    }
}

impl TaskHistory for TaskStore {
    fn observe_batch(&self, rows: &[Value]) -> Result<()> {
        TaskStore::observe_batch(self, rows)
    }
    fn adopt(&self, from: &str, to: &str) -> Result<()> {
        TaskStore::adopt(self, from, to)
    }
}

impl WakeObserver for Wakes {
    fn prime(&self, rows: &[Value]) {
        Wakes::prime(self, rows)
    }
    fn observe(&self, row: &Value, now_ms: i64) {
        Wakes::observe(self, row, now_ms)
    }
    fn forget(&self, id: &str) {
        Wakes::forget(self, id)
    }
}

impl ManagerLineage for Lineage {
    fn manual_admission(&self, ids: &[&str]) -> Result<LineageGuard> {
        Ok(Box::new(self.state.manual_admission(ids)?))
    }
    fn note_manual_reparent(
        &self,
        from: &str,
        to: &str,
        workers: &[String],
        successor: Value,
    ) -> Result<()> {
        self.state
            .note_manual_reparent(from, to, workers, successor)
    }
    fn wake_target(&self, id: &str) -> Result<String> {
        self.state.wake_target(id)
    }
    fn send<'a>(
        &'a self,
        engine: &'a EmbeddedClient,
        target: &'a str,
        text: &'a str,
        delivery: Delivery,
        sender: MessageSender,
        uuid: Option<&'a str>,
        images: &'a [String],
    ) -> BoxFuture<'a, Result<TrackedSend>> {
        Box::pin(async move {
            let result = manager_replacements::messages::send_engine_with(
                engine,
                &self.tracker,
                target,
                text,
                &[],
                delivery,
                sender,
                uuid,
                images,
            )
            .await?;
            Ok(match &result.outcome {
                SendOutcome::Accepted => TrackedSend::Accepted(result.wire()),
                SendOutcome::Rejected { reason, .. } => TrackedSend::Rejected(reason.clone()),
                SendOutcome::Uncertain(reason) => TrackedSend::Uncertain(reason.clone()),
            })
        })
    }
}

impl WorkflowRows for workflow_artifacts::Service {
    fn enrich(&self, row: Value) -> Value {
        workflow_artifacts::Service::enrich(self, row)
    }
    fn identity(&self, row: &Value) -> Value {
        workflow_artifacts::Service::identity(self, row)
    }
    fn merge(&self, row: Value, update: &Value) -> Value {
        workflow_artifacts::merge(row, update)
    }
    fn set_sink(&self, sink: WorkflowSink) {
        workflow_artifacts::Service::set_sink(self, sink)
    }
}
