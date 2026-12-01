//! The Launch slice of the published view: the model catalog, installed
//! provider CLIs, and spawns and handoffs in flight or just finished.
use std::collections::BTreeMap;

use crate::kernel::SessionId;
use crate::launch::{Catalog, handoff};

#[derive(Clone, Debug, Default)]
pub struct LaunchState {
    pub catalog: Catalog,
    /// Whether each provider's CLI is installed on the hub's host, from
    /// `providers.checkAll`. A provider missing here is unknown.
    pub installed: BTreeMap<String, bool>,
    pub creating: bool,
    pub spawn_receipt: Option<SpawnReceipt>,
    /// The handoff in flight (at most one per connection).
    pub handoff: Option<handoff::Progress>,
    /// The latest finished handoff, including refusals and failures.
    pub handoff_receipt: Option<handoff::HandoffReceipt>,
}

crate::typed_slots!(LaunchState {});

#[derive(Clone, Debug)]
pub struct SpawnReceipt {
    pub number: u64,
    pub session: Option<SessionId>,
    pub error: Option<String>,
    pub unsent_message: Option<String>,
}
