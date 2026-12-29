//! The Topology context's requests: Hosts, the work queue's placement,
//! remote access and moving sessions between linked machines.
use anyhow::{Result, ensure};
use serde_json::{Value, json};

use crate::kernel::methods;
use crate::requests::{FollowUp, Policy, Settled};
use crate::topology::session_move::{Act, Ask, Brief};
use crate::topology::state::TopologyState;
use crate::wire::backend::Backend;

/// The owner's writes from the Hosts view, each answered with a fresh
/// Hosts snapshot (see `Backend::hosts_snapshot`).
#[derive(Clone, Debug, PartialEq)]
pub enum HostAction {
    /// Cancel a queued item on `host` (`local` or a peer).
    Cancel { id: String, host: String },
    /// A `queue.setConfig` patch for this hub's limits.
    SetConfig(Value),
}

#[derive(Clone, Debug)]
pub enum Request {
    /// Every host's resources, queue and limits (`hosts.resources`,
    /// `queue.list {includePeers}`, `queue.targets`, `queue.config`), read
    /// together; see `hosts::Snapshot`.
    Hosts,
    /// A Hosts write, answered with a fresh snapshot. Never superseded.
    HostAction(HostAction),
    /// Where a spawn of `provider` could run (`queue.targets`), for the
    /// launch host picker. With `cwd` (the local project), each target also
    /// says where that folder is there (`resolvedCwd`, `resolvedVia`,
    /// `suggestions`).
    QueueTargets {
        provider: Option<String>,
        cwd: Option<String>,
    },
    /// A launch through the work queue (`queue.submit` params). Never
    /// superseded: the hub may already have enqueued it.
    QueueSubmit(Value),
    /// Tailscale sharing and phone pairings on the connected hub.
    Remote,
    /// An owner change to sharing; answers with the refreshed `Remote` state.
    /// Its own key, so a refresh never cancels a half-applied change.
    RemoteAction(crate::topology::remote::Action),
    /// The connected hub's `peers.json`, as its owner's editor shows it.
    PeerConfig,
    /// Add or remove a linked machine; answers with the new `peers.json`.
    /// Never superseded: the hub may already have written the file.
    PeerAction(crate::topology::federation::PeerAction),
    /// The devices subscribed to phone notifications (`push.list`).
    PushDevices,
    /// A test notification to the device at this endpoint, answered with
    /// how it went and the devices again. Its own key, so a refresh of the
    /// list never cancels a test that is out.
    PushTest(String),
    /// What moving a session would do (`sessions.moveCheck`). Only reads, on
    /// both machines; a newer one replaces it.
    MoveCheck(Ask),
    /// Start that move (`sessions.move`). Never superseded: the hub may have
    /// begun it.
    MoveStart { ask: Ask, brief: Brief },
    /// Every move the hub knows (`sessions.moves`).
    Moves,
    /// Go on with a stopped move, or cancel one. Never superseded.
    MoveAct { id: String, act: Act },
}

impl Policy for Request {
    /// Hosts, the work queue, sharing and linked machines: only a move of a
    /// session names one. A queued launch (`QueueSubmit`) starts a new one, under an
    /// id the hub mints; a host action names a queue item, not a session.
    fn sessions(&self) -> Vec<&str> {
        match self {
            Self::Hosts
            | Self::HostAction(HostAction::Cancel { .. } | HostAction::SetConfig(_))
            | Self::QueueTargets { .. }
            | Self::QueueSubmit(_)
            | Self::Remote
            | Self::RemoteAction(_)
            | Self::PeerConfig
            | Self::PeerAction(_)
            | Self::PushDevices
            | Self::PushTest(_)
            | Self::Moves
            | Self::MoveAct { .. } => Vec::new(),
            Self::MoveCheck(ask) | Self::MoveStart { ask, .. } => vec![ask.session.as_str()],
        }
    }

    fn key(&self) -> &'static str {
        match self {
            Self::Hosts => "hosts",
            Self::HostAction(_) => "host-action",
            Self::QueueTargets { .. } => "queue-targets",
            Self::QueueSubmit(_) => "queue-submit",
            Self::Remote => "remote",
            Self::RemoteAction(_) => "remote-action",
            Self::PeerConfig => "peer-config",
            Self::PeerAction(_) => "peer-action",
            Self::PushDevices => "push-devices",
            Self::PushTest(_) => "push-test",
            Self::MoveCheck(_) => "move-check",
            Self::MoveStart { .. } => "move-start",
            Self::Moves => "moves",
            Self::MoveAct { .. } => "move-act",
        }
    }

    fn never_superseded(&self) -> bool {
        matches!(
            self,
            Self::HostAction(_)
                | Self::QueueSubmit(_)
                | Self::PeerAction(_)
                | Self::MoveStart { .. }
                | Self::MoveAct { .. }
        )
    }

    fn method(&self) -> Option<&'static str> {
        match self {
            Self::PeerConfig => Some(methods::FEDERATION_PEER_CONFIG),
            Self::PeerAction(action) => Some(action.wire().0),
            Self::MoveCheck(_) => Some(methods::SESSIONS_MOVE_CHECK),
            Self::MoveStart { .. } => Some(methods::SESSIONS_MOVE),
            Self::Moves => Some(methods::SESSIONS_MOVES),
            Self::MoveAct { act, .. } => Some(act.method()),
            _ => None,
        }
    }

    /// The Hosts page and a launch's targets stay on screen while a re-read
    /// (the page's own, another folder, a refresh) is running, and so do the
    /// moves, read again with every step of one.
    fn keeps(&self, _before: &Self, before_failed: bool) -> bool {
        matches!(self, Self::Hosts | Self::QueueTargets { .. } | Self::Moves) && !before_failed
    }
}

impl Request {
    /// Make the wire calls that answer this request.
    pub async fn run(&self, backend: &Backend) -> Result<Value> {
        match self {
            Self::Hosts => Ok(backend.hosts_snapshot().await),
            Self::HostAction(action) => {
                match action {
                    HostAction::Cancel { id, host } => {
                        backend.queue_cancel(id, host).await?;
                    }
                    HostAction::SetConfig(patch) => {
                        ensure!(patch.is_object(), "A limits change must be an object.");
                        backend.queue_set_config(patch.clone()).await?;
                    }
                }
                Ok(backend.hosts_snapshot().await)
            }
            Self::QueueTargets { provider, cwd } => {
                backend
                    .queue_targets(provider.as_deref(), cwd.as_deref())
                    .await
            }
            Self::QueueSubmit(params) => {
                let submitted = backend.queue_submit(params.clone()).await?;
                ensure!(
                    crate::topology::hosts::parse_submitted(&submitted).is_some(),
                    "The hub accepted the work but did not say where it landed."
                );
                Ok(submitted)
            }
            Self::Remote => crate::topology::remote::state(backend).await,
            Self::RemoteAction(action) => crate::topology::remote::apply(backend, action).await,
            Self::PeerConfig => {
                backend
                    .call(methods::FEDERATION_PEER_CONFIG, json!({}))
                    .await
            }
            Self::PeerAction(action) => {
                if let Some(problem) = action.problem() {
                    anyhow::bail!("{problem}");
                }
                let (method, params) = action.wire();
                backend.call(method, params).await
            }
            Self::PushDevices => crate::topology::push::devices(backend).await,
            Self::PushTest(endpoint) => crate::topology::push::test(backend, endpoint).await,
            Self::MoveCheck(ask) => {
                backend
                    .call(methods::SESSIONS_MOVE_CHECK, ask.params())
                    .await
            }
            Self::MoveStart { ask, brief } => {
                let mut params = ask.params();
                params["brief"] = json!(brief.wire());
                backend.call(methods::SESSIONS_MOVE, params).await
            }
            Self::Moves => backend.call(methods::SESSIONS_MOVES, json!({})).await,
            Self::MoveAct { id, act } => backend.call(act.method(), json!({"moveId": id})).await,
        }
    }
}

/// Fold a finished Topology request: a fresh Hosts snapshot already shows
/// what the events since the last one reported.
pub fn apply(
    request: &Request,
    settled: &Settled<'_>,
    state: &mut TopologyState,
) -> Option<FollowUp> {
    if matches!(request, Request::Hosts | Request::HostAction(_)) && settled.ok() {
        let snapshot = crate::topology::hosts::Snapshot::parse(settled.reply);
        state.hosts_live.settle(&snapshot);
    }
    // The links changed: read them, and the new machine's sessions, again.
    if matches!(request, Request::PeerAction(_)) && settled.ok() {
        return Some(FollowUp::PeersChanged);
    }
    // Refused too: "is already being moved" is about one not listed yet.
    if matches!(request, Request::MoveStart { .. } | Request::MoveAct { .. }) {
        return Some(FollowUp::MovesChanged);
    }
    None
}
