//! What the spawn coordinator asks of the Fleet that dispatches through it,
//! owned here so Launch does not depend on Fleet's implementation (see
//! `docs/architecture/domain-model.md`, section 6). Fleet depends on Launch:
//! it implements these ports (`services::fleet::hooks`) and the hub injects
//! them in `services::Services::build`.
//!
//! Two ports, as Fleet has two parts a spawn touches:
//! - [`DispatchAdmission`]: the workflow runtime over the **Dispatch
//!   records**: owner lookups, workflow step claims, and the record a tracked
//!   spawn leaves;
//! - [`LaunchLineage`]: the **Manager replacement** journal, which a spawn
//!   consults for lineage and tells about the children and managers it
//!   launches.
use crate::services::sessions::snapshots::SnapshotEnricher;
use anyhow::Result;
use serde_json::Value;

/// A workflow step a spawn claimed: the reservation that only `token` can
/// finish or release, and the spawn parameters and dispatch template the
/// step resolves to.
pub struct WorkflowClaim {
    pub task_id: String,
    pub token: String,
    pub params: Value,
    pub template: Value,
}

/// Dispatch records and the workflow runtime over them, as a spawn sees
/// them.
pub trait DispatchAdmission: Send + Sync {
    /// The session row of `id` with its host metadata, as dispatch records
    /// see their owner.
    fn owner_snapshot(&self, id: &str) -> Option<Value>;
    /// Refuse an `owner` row that is not a live local Fleet Manager.
    fn require_manager(&self, owner: &Value) -> Result<()>;
    /// Claim the workflow step `params` names for `owner`, under the record
    /// transaction and before any worktree, token or provider IO.
    fn claim_workflow_step(&self, params: &Value, owner: &str) -> Result<WorkflowClaim>;
    /// Check a tracked spawn's record input before anything is launched.
    fn validate_admission(&self, input: &Value) -> Result<()>;
    /// Record a launched dispatch; `authorize` runs inside the record
    /// transaction. The ids a new record got, or `None` when it tracks none.
    fn accept(
        &self,
        input: Value,
        authorize: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<Value>>;
    /// Finish or drop the workflow step reservation `token` holds.
    fn release_workflow_dispatch(&self, task: &str, token: &str) -> Result<()>;
}

/// A session the user resumes with a message first hears what became of its
/// children: what the closing app cut short, put before that message.
pub(crate) trait ReturningParent: Send + Sync {
    fn children_note(&self, id: &str) -> Option<String>;
    /// The message that carried the note was launched, or not.
    fn children_told(&self, id: &str, delivered: bool);
}

/// Held while a spawn's lineage admission lasts.
pub(crate) type LineageGuard = Box<dyn std::any::Any + Send>;

/// The manager replacement journal, as a spawn sees it. It is also the
/// snapshot enricher a lineage walk applies after the launch lifecycle.
pub(crate) trait LaunchLineage: SnapshotEnricher {
    /// The journal's metadata for `id`, live or ended.
    fn metadata(&self, id: &str) -> Option<Value>;
    /// Refuse resuming `id` while a replacement involves it.
    fn assert_resume(&self, id: &str) -> Result<()>;
    /// Hold off replacement operations on `ids` while the guard lives.
    fn admit_spawn(&self, ids: &[&str]) -> Result<LineageGuard>;
    /// Remember a launched child's metadata before the engine sees it.
    fn remember_child(&self, metadata: Value) -> Result<()>;
    /// Remember how a Fleet Manager was launched, for its replacement.
    fn remember_launch(&self, id: &str, launch: Value) -> Result<()>;
    /// Drop the metadata of a child whose launch never started.
    fn forget_unclaimed_metadata(&self, id: &str) -> Result<()>;
}
