//! The Topology slice of the published view: Hosts and the work queue.
use crate::topology::hosts::Live;

#[derive(Clone, Debug, Default)]
pub struct TopologyState {
    /// `host.resources` and `queue.changed` events since the last Hosts
    /// snapshot, local and forwarded from peers; see [`Live`].
    pub hosts_live: Live,
}

crate::typed_slots!(TopologyState {});
