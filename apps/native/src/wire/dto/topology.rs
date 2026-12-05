//! Topology replies read into the Topology slice's slots.
use serde_json::Value;

use crate::requests::Reply;
use crate::topology::hosts::{self, Snapshot, Targets};
use crate::topology::push::{Devices, Tested};
use crate::topology::remote::Remote;
use crate::topology::state::Submitted;

/// The Hosts snapshot (or a Hosts write's fresh one); no answer unless it is
/// an object.
impl Reply for Snapshot {
    fn parse(reply: &Value) -> Option<Self> {
        reply.is_object().then(|| Snapshot::parse(reply))
    }
}

/// `queue.targets`; no answer without a `targets` array.
impl Reply for Targets {
    fn parse(reply: &Value) -> Option<Self> {
        hosts::parse_targets(reply)
    }
}

/// `queue.submit`: the queued item and where it went.
impl Reply for Submitted {
    fn parse(reply: &Value) -> Option<Self> {
        hosts::parse_submitted(reply).map(|(host, item)| Submitted { host, item })
    }
}

/// `remote.status` (or a change's new state); no answer unless an object.
impl Reply for Remote {
    fn parse(reply: &Value) -> Option<Self> {
        reply.is_object().then(|| Remote::parse(reply))
    }
}

/// `federation.peerConfig` (or a peer change's answer).
impl Reply for crate::topology::federation::PeerConfig {
    fn parse(reply: &Value) -> Option<Self> {
        crate::topology::federation::PeerConfig::parse(reply)
    }
}

/// `push.list`; no answer without a `subscriptions` array.
impl Reply for Devices {
    fn parse(reply: &Value) -> Option<Self> {
        reply["subscriptions"]
            .is_array()
            .then(|| Devices::parse(reply))
    }
}

/// A device test: `{endpoint, test, devices}`; no answer without a test.
impl Reply for Tested {
    fn parse(reply: &Value) -> Option<Self> {
        reply["test"].is_object().then(|| Tested::parse(reply))
    }
}
