//! The Topology slice of the published view: Hosts, the work queue's
//! placement and remote access.
use crate::kernel::events;
use crate::requests::{Slot, TopologyRequest};
use crate::topology::federation::{Links, PeerConfig};
use crate::topology::hosts::{Item, LOCAL, Live, Resources, Snapshot, Targets};
use crate::topology::push::{Devices, Tested};
use crate::topology::remote::Remote;
use serde_json::Value;

#[derive(Clone, Debug, Default)]
pub struct TopologyState {
    /// `hosts.resources` and `queue.changed` events since the last Hosts
    /// snapshot, local and forwarded from peers; see [`Live`].
    pub hosts_live: Live,
    /// The connected hub's latest sample while its machine is overloaded, for
    /// the sidebar's warning. Kept on every page, not only on Hosts.
    pub overloaded: Option<Box<Resources>>,
    /// The Hosts snapshot (`Request::Hosts`).
    pub hosts: Slot<Snapshot, TopologyRequest>,
    /// A Hosts write (cancel, limits), answered with a fresh snapshot.
    pub host_action: Slot<Snapshot, TopologyRequest>,
    /// `queue.targets` for the launch picker; its request names the folder.
    pub targets: Slot<Targets, TopologyRequest>,
    /// A launch sent through the queue, and where it was placed.
    pub submit: Slot<Submitted, TopologyRequest>,
    /// Remote access (`Request::Remote`).
    pub remote: Slot<Remote, TopologyRequest>,
    /// A remote-access change, answered with the new state.
    pub remote_action: Slot<Remote, TopologyRequest>,
    /// The connected hub's links to other machines (`federation.peers`),
    /// kept current by `hub.peer.*` events. Their sessions are in the
    /// roster, keyed by machine (see [`crate::topology::federation`]).
    pub peers: Links,
    /// The owner's view of `peers.json` (`federation.peerConfig`).
    pub peer_config: Slot<PeerConfig, TopologyRequest>,
    /// A peer added or removed, answered with the new `peers.json`.
    pub peer_action: Slot<PeerConfig, TopologyRequest>,
    /// Devices subscribed to phone notifications (`Request::PushDevices`).
    pub push_devices: Slot<Devices, TopologyRequest>,
    /// A test notification to one device, with the devices after it.
    pub push_test: Slot<Tested, TopologyRequest>,
}

crate::typed_slots!(TopologyState {
    "hosts" => hosts,
    "host-action" => host_action,
    "queue-targets" => targets,
    "queue-submit" => submit,
    "remote" => remote,
    "remote-action" => remote_action,
    "peer-config" => peer_config,
    "peer-action" => peer_action,
    "push-devices" => push_devices,
    "push-test" => push_test,
});

impl TopologyState {
    /// Take a `hosts.resources` event of the connected hub itself. Returns
    /// whether the view changed: a machine that is not overloaded has nothing
    /// to show, so its samples cost no redraw.
    pub fn note_overload(&mut self, topic: &str, hub: Option<&str>, data: &Value) -> bool {
        let peer = hub.or_else(|| data["hub"].as_str()).unwrap_or_default();
        if topic != events::HOSTS_RESOURCES || !["", LOCAL].contains(&peer) {
            return false;
        }
        let next = Resources::parse(data).filter(|sample| sample.overload.is_some());
        if next.is_none() && self.overloaded.is_none() {
            return false;
        }
        self.overloaded = next.map(Box::new);
        true
    }

    /// The newest snapshot the hub returned, from a read or a write.
    pub fn host_snapshot(&self) -> Option<&Snapshot> {
        newest([&self.hosts, &self.host_action])
    }

    /// The newest `peers.json` the hub described, from a read or a change.
    pub fn peer_config_state(&self) -> Option<&PeerConfig> {
        newest([&self.peer_config, &self.peer_action])
    }

    /// The newest remote-access state, from a read or a change.
    pub fn remote_state(&self) -> Option<&Remote> {
        newest([&self.remote, &self.remote_action])
    }

    /// The newest list of phone-notification devices, from a read or a test.
    pub fn push_devices(&self) -> Option<&Devices> {
        let read = self
            .push_devices
            .ready()
            .map(|devices| (self.push_devices.number, devices));
        let tested = self
            .push_test
            .ready()
            .map(|tested| (self.push_test.number, &tested.devices));
        [read, tested]
            .into_iter()
            .flatten()
            .max_by_key(|(number, _)| *number)
            .map(|(_, devices)| devices)
    }
}

/// The latest answer among `slots`. One a running re-read keeps still
/// counts, as of the request it answered, so a write's newer answer wins.
fn newest<T, const N: usize>(slots: [&Slot<T, TopologyRequest>; N]) -> Option<&T> {
    slots
        .into_iter()
        .filter_map(|slot| {
            let kept = slot.value.as_deref().filter(|_| slot.error.is_none());
            Some((slot.answered, kept?))
        })
        .max_by_key(|(number, _)| *number)
        .map(|(_, value)| value)
}

/// Where `queue.submit` placed a launch.
#[derive(Clone, Debug, PartialEq)]
pub struct Submitted {
    /// `local`, or the peer's name.
    pub host: String,
    pub item: Item,
}

#[cfg(test)]
mod reread_tests {
    use super::*;
    use crate::requests::{AnySlot, ContextRequest, Policy as _};
    use serde_json::json;

    fn snapshot(memory: u64) -> serde_json::Value {
        json!({"resources": {"host": "studio", "sampledAt": 1, "memory": {"totalMb": memory}}})
    }

    /// The Hosts page re-reads every ten seconds: blanking it for each one
    /// loses the page and where it was scrolled to.
    #[test]
    fn only_the_connected_machines_overload_is_kept_and_only_while_it_lasts() {
        let mut state = TopologyState::default();
        let topic = events::HOSTS_RESOURCES;
        let calm = json!({"sampledAt": 1, "overload": null});
        let busy = json!({"sampledAt": 2, "overload": {"since": 7, "causes": ["memory"]}});
        assert!(!state.note_overload(topic, None, &calm), "no redraw");
        assert!(!state.note_overload(topic, Some("gpu-box"), &busy));
        assert!(!state.note_overload(events::QUEUE_CHANGED, None, &busy));
        assert!(state.note_overload(topic, Some(""), &busy));
        let overload = state.overloaded.clone().unwrap().overload.unwrap();
        assert_eq!(
            (overload.since, overload.cpu, overload.memory),
            (7, false, true)
        );
        assert!(state.note_overload(topic, None, &calm));
        assert!(state.overloaded.is_none());
    }

    #[test]
    fn hosts_stay_on_screen_through_a_reread_and_a_later_write_wins() {
        let read = || ContextRequest::Topology(TopologyRequest::Hosts);
        let write = || {
            ContextRequest::Topology(TopologyRequest::HostAction(
                crate::topology::requests::HostAction::SetConfig(json!({})),
            ))
        };
        let shown = |state: &TopologyState| {
            let resources = state.host_snapshot()?.resources.as_ref().ok()?;
            resources.memory_total_mb
        };
        let mut state = TopologyState::default();
        state.hosts.begin(1, read(), false);
        assert_eq!(shown(&state), None);
        state.hosts.finish(1, read(), &snapshot(1), None);
        assert!(read().keeps(&read(), false));
        state.hosts.begin(2, read(), true);
        assert_eq!(shown(&state), Some(1.));
        state.hosts.finish(2, read(), &snapshot(2), None);
        // A write answers with a snapshot; the read after it is running.
        state.host_action.begin(3, write(), false);
        assert_eq!(shown(&state), Some(2.));
        state.host_action.finish(3, write(), &snapshot(3), None);
        state.hosts.begin(4, read(), true);
        assert_eq!(
            shown(&state),
            Some(3.),
            "not the read from before the write"
        );
        state.hosts.finish(4, read(), &snapshot(4), None);
        assert_eq!(shown(&state), Some(4.));
    }
}
