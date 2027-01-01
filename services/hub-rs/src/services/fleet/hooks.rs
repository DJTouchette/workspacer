//! Fleet's side of the session service: [`SessionHooks`] implements the
//! `FleetHooks` port Sessions owns (`services::sessions::fleet_hooks`).
//! Fleet's side of a spawn: the workflow runtime and the replacement state
//! implement the ports Launch owns (`services::launch::fleet_hooks`).
use super::{
    fleet_messages,
    manager_replacements::{self, MessageTracker, ReplacementState, SendOutcome},
    task_store::{self, TaskStore},
    wakes::Wakes,
    workflow_artifacts,
    workflow_runtime::WorkflowRuntime,
};
use crate::services::launch::fleet_hooks::{
    self as launch_hooks, DispatchAdmission, LaunchLineage, WorkflowClaim,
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
    pub lookout: Option<Arc<super::lookout::Lookout>>,
    pub delivery: Option<Arc<super::delivery::FleetDelivery>>,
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
    fn attach_send(&self, send: crate::services::sessions::fleet_hooks::HubSend) {
        if let Some(delivery) = &self.delivery {
            delivery.attach(send);
        }
    }
    fn sender_header(&self, from: &str, label: &str) -> String {
        // The assistant goes by the name the user gave it, whatever its
        // session was labelled when it started.
        match &self.lookout {
            Some(lookout) if lookout.was_lookout(from) => {
                fleet_messages::assistant_header(from, &lookout.name())
            }
            _ => fleet_messages::sender_header(from, label),
        }
    }
    fn lookout(&self) -> Option<Arc<dyn crate::services::sessions::fleet_hooks::LookoutObserver>> {
        self.lookout.clone().map(|lookout| {
            lookout as Arc<dyn crate::services::sessions::fleet_hooks::LookoutObserver>
        })
    }
}

impl TaskHistory for TaskStore {
    fn observe_batch(&self, rows: &[Value]) -> Result<()> {
        TaskStore::observe_batch(self, rows)
    }
    fn adopt(&self, from: &str, to: &str) -> Result<()> {
        TaskStore::adopt(self, from, to)
    }
    fn continue_as(&self, from: &str, to: &str) -> Result<()> {
        TaskStore::continue_as(self, from, to)
    }
}

impl crate::services::launch::fleet_hooks::ReturningParent for Wakes {
    fn children_note(&self, id: &str) -> Option<String> {
        Wakes::children_note(self, id)
    }
    fn children_told(&self, id: &str, delivered: bool) {
        Wakes::children_told(self, id, delivered)
    }
}

impl WakeObserver for Wakes {
    fn prime(&self, rows: &[Value]) {
        Wakes::prime(self, rows)
    }
    fn worked(&self, id: &str) {
        Wakes::worked(self, id)
    }
    fn observe(&self, row: &Value, now_ms: i64) {
        Wakes::observe(self, row, now_ms)
    }
    fn forget(&self, id: &str) {
        Wakes::forget(self, id);
    }
    fn report_leaving<'a>(
        &'a self,
        id: &'a str,
        switched: Option<&'a str>,
    ) -> futures_util::future::BoxFuture<'a, ()> {
        Box::pin(Wakes::report_leaving(self, id, switched))
    }
    fn tell_assistant<'a>(
        &'a self,
        author: &'a str,
        to: &'a str,
        text: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<bool>> {
        Box::pin(Wakes::tell_assistant(self, author, to, text))
    }
    fn stopping(&self, id: &str, by_user: bool) {
        Wakes::stopping(self, id, by_user)
    }
    fn continued(&self, from: &str, row: &Value) {
        Wakes::continued(self, from, row)
    }
    fn children_note(&self, id: &str) -> Option<String> {
        Wakes::children_note(self, id)
    }
    fn children_told(&self, id: &str, delivered: bool) {
        Wakes::children_told(self, id, delivered)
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
                SendOutcome::Rejected { status, reason } => {
                    TrackedSend::Rejected(*status, reason.clone())
                }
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

impl DispatchAdmission for WorkflowRuntime {
    fn owner_snapshot(&self, id: &str) -> Option<Value> {
        WorkflowRuntime::owner_snapshot(self, id)
    }
    fn require_manager(&self, owner: &Value) -> Result<()> {
        task_store::manager(owner)
    }
    fn claim_workflow_step(&self, params: &Value, owner: &str) -> Result<WorkflowClaim> {
        let admission = self.admit(params, owner)?;
        Ok(WorkflowClaim {
            task_id: admission.task_id,
            token: admission.token,
            params: admission.params,
            template: admission.template,
        })
    }
    fn validate_admission(&self, input: &Value) -> Result<()> {
        self.tasks.validate_admission(input)
    }
    fn accept(
        &self,
        input: Value,
        authorize: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<Value>> {
        self.tasks.accept(input, authorize)
    }
    fn release_workflow_dispatch(&self, task: &str, token: &str) -> Result<()> {
        self.tasks.release_workflow_dispatch(task, token)
    }
}

/// The replacement state as a spawn sees it. A newtype because the state's
/// own `admit` takes `&Arc<Self>`.
pub(crate) struct SpawnLineage(pub Arc<ReplacementState>);

impl crate::services::sessions::snapshots::SnapshotEnricher for SpawnLineage {
    fn enrich_snapshot(&self, row: Value) -> Value {
        crate::services::sessions::snapshots::SnapshotEnricher::enrich_snapshot(&*self.0, row)
    }
}

impl LaunchLineage for SpawnLineage {
    fn metadata(&self, id: &str) -> Option<Value> {
        self.0.metadata(id)
    }
    fn assert_resume(&self, id: &str) -> Result<()> {
        self.0.assert_resume(id)
    }
    fn admit_spawn(&self, ids: &[&str]) -> Result<launch_hooks::LineageGuard> {
        Ok(Box::new(self.0.admit(ids)?))
    }
    fn remember_child(&self, metadata: Value) -> Result<()> {
        self.0.remember_child(metadata)
    }
    fn remember_launch(&self, id: &str, launch: Value) -> Result<()> {
        self.0.remember_launch(id, launch)
    }
    fn forget_unclaimed_metadata(&self, id: &str) -> Result<()> {
        self.0.forget_unclaimed_metadata(id)
    }
}
