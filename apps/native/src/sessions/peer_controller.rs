//! Linked machines' sessions in the roster (hub federation; see
//! [`crate::topology::federation`]).
//!
//! The connected hub's links come from `federation.peers` and its
//! `hub.peer.connected` / `hub.peer.disconnected` events. Each connected
//! peer's roster is seeded with `hub:<peer>/sessions.snapshots` and kept
//! current by the `sessions.snapshot` events the hub republishes stamped
//! with the peer's name. Rows are keyed `hub:<peer>/<id>`, so the same id on
//! two machines stays two rows. A peer going offline keeps its rows; the
//! roster greys them as unreachable until the link is back. So it does for a
//! client started meanwhile, from [`super::linked_rows`].
use anyhow::Result;
use serde_json::{Value, json};
use tokio::time::Instant;

use std::collections::{BTreeMap, BTreeSet};

use crate::controller::*;
use crate::kernel::{SessionId, events, methods};
use crate::topology::federation;
use crate::wire::dto::session::SessionPatch;

/// A linked machine's roster read on its way.
pub(crate) struct PeerSeed {
    pub begun: Instant,
    /// Its snapshot events since (see `ControllerLoop::fleet_overlay`).
    pub overlay: BTreeMap<SessionId, SessionPatch>,
}

impl PeerSeed {
    pub(crate) fn begun_now() -> Self {
        Self {
            begun: Instant::now(),
            overlay: BTreeMap::new(),
        }
    }
}

impl ControllerLoop {
    /// Read the connected hub's links. A hub without federation (or one
    /// this client may not ask) shows only its own sessions.
    pub(crate) fn fetch_peers(&mut self) {
        if !self.view.shell.connected || !self.view.may_call(methods::FEDERATION_PEERS) {
            return;
        }
        let backend = self.backend.clone();
        let (epoch, news) = (self.epoch, self.peers_news);
        self.push_in_flight(Box::pin(async move {
            Completion::Peers(
                epoch,
                news,
                backend.call(methods::FEDERATION_PEERS, json!({})).await,
            )
        }));
    }

    /// Adopt the links, forget rows of machines no longer linked (except an
    /// open conversation), and re-read each connected machine's roster.
    pub(crate) fn peers_read(&mut self, result: Result<Value>) -> bool {
        let Some(links) = result.ok().as_ref().and_then(federation::Links::parse) else {
            return false;
        };
        let selected = self.view.sessions.selected.clone();
        let before = self.sessions.len();
        self.sessions.retain(|id, _| {
            federation::host_of(id.as_str()).is_none_or(|host| links.contains_key(host))
                || selected.as_ref() == Some(id)
        });
        if self.sessions.len() != before {
            self.fleet_dirty = true;
        }
        let connected: Vec<String> = links
            .iter()
            .filter(|(_, link)| link.connected)
            .map(|(name, _)| name.clone())
            .collect();
        self.resumes_unlinked(|host| links.contains_key(host));
        self.view.topology.peers = federation::Links { links, read: true };
        self.show_linked_away();
        for host in connected {
            self.seed_peer(host);
        }
        true
    }

    /// Read one linked machine's whole roster through the connected hub.
    pub(crate) fn seed_peer(&mut self, host: String) {
        if !self.view.shell.connected
            || !federation::peer_name(&host)
            || !self.view.may_call(methods::SESSIONS_SNAPSHOTS)
            || self.peer_seeds.contains_key(&host)
        {
            return;
        }
        self.peer_seeds.insert(host.clone(), PeerSeed::begun_now());
        let backend = self.backend.clone();
        let epoch = self.epoch;
        let method = format!("hub:{host}/{}", methods::SESSIONS_SNAPSHOTS);
        self.push_in_flight(Box::pin(async move {
            let result = backend.call(&method, json!({})).await;
            Completion::PeerFleet(epoch, host, result)
        }));
    }

    /// Replace `host`'s rows with its roster. A failed read keeps them: the
    /// machine may only be slow, and its link state says whether it is gone.
    pub(crate) fn peer_fleet_read(&mut self, host: String, result: Result<Value>) -> bool {
        let seed = self.peer_seeds.remove(&host);
        let Some(rows) = result
            .ok()
            .and_then(|reply| crate::wire::dto::session::roster_rows(reply, MAX_SESSIONS))
        else {
            return false;
        };
        let selected = self.view.sessions.selected.clone();
        self.sessions.retain(|id, _| {
            federation::host_of(id.as_str()) != Some(host.as_str()) || selected.as_ref() == Some(id)
        });
        self.view.sessions.kept_hosts.remove(&host);
        if let Some(kept) = &mut self.linked_rows {
            kept.read.insert(host.clone());
        }
        // A reply of more rows than are held is cut: it lists only some.
        let whole = rows.len() < MAX_SESSIONS;
        let mut listed = BTreeSet::new();
        for row in rows {
            if let Some(row) = federation::qualify_row(&host, row) {
                listed.extend(crate::wire::dto::session_id(&row).map(SessionId::from));
                self.upsert(&crate::wire::dto::session::whole_row(row));
            }
        }
        if let Some(seed) = seed {
            for (id, patch) in seed.overlay {
                self.upsert_patch(&patch);
                listed.insert(id);
            }
            self.resumed_sessions_listed(Some(&host), seed.begun.into_std(), |id| {
                whole && !listed.contains(id)
            });
        }
        self.fleet_dirty = true;
        true
    }

    /// `hub.peer.connected` / `hub.peer.disconnected` from the connected hub.
    pub(crate) fn peer_event(&mut self, topic: &str, data: &Value) {
        let Some(host) = data["peer"].as_str().filter(|h| federation::peer_name(h)) else {
            return;
        };
        let host = host.to_owned();
        let connected = topic == events::HUB_PEER_CONNECTED;
        self.peers_news += 1;
        let peers = &self.view.topology.peers;
        if !connected && peers.read && !peers.links.contains_key(&host) {
            // A link removed from the peers file says goodbye after the
            // roster that no longer lists it: it is gone, not unreachable.
            return;
        }
        let known = peers.links.contains_key(&host);
        let link = self
            .view
            .topology
            .peers
            .links
            .entry(host.clone())
            .or_default();
        link.connected = connected;
        if !known {
            // The event does not say what may be sent there.
            self.fetch_peers();
        }
        let link = self.view.topology.peers.links.get_mut(&host).unwrap();
        if connected {
            link.power_paused = false;
            // Connected, or reseed after the link fell behind (`resync`).
            self.seed_peer(host);
        } else {
            self.show_linked_away();
        }
        self.fleet_dirty = true;
    }

    /// A `sessions.snapshot` the connected hub republished for `host`.
    pub(crate) fn peer_snapshot(&mut self, host: &str, data: Value) {
        let Some(row) = federation::qualify_row(host, data) else {
            return;
        };
        self.upsert(&row);
        self.overlay_snapshot(&row);
        if let Some(id) = crate::wire::dto::session_id(&row) {
            self.resumed_session_described(&id.into());
        }
        // A snapshot is a sign of life: a link the roster thought offline is back.
        if let Some(link) = self.view.topology.peers.links.get_mut(host)
            && !link.connected
        {
            link.connected = true;
            self.peers_news += 1;
            self.fleet_dirty = true;
            self.seed_peer(host.to_owned());
        }
    }
}
