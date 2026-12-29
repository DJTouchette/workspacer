//! Terminals of a linked machine, shown here one at a time.
//!
//! A link carries no terminal output by itself. While a connection of this
//! hub is attached to a peer's terminal (`hub:<peer>/sessions.attachTerminal`)
//! the link also asks that peer for this one terminal's output, and passes it
//! on as `pty.bytes.hub:<peer>/<id>`: a topic of its own, so nothing a peer
//! sends can be taken for the output of a terminal here.
//!
//! To the peer the whole link is one viewer, so its viewers are counted here:
//! each holds a lease as it would on the peer, and the last to go ends it.
use super::*;
use crate::services::sessions::terminals::{LEASE, terminal_id};
use events::{PTY_BYTES_PREFIX, PTY_DESYNC, PTY_EXIT};
use std::{collections::BTreeMap, time::Instant};

/// The most terminals of one peer shown at once.
const MAX_WATCHED: usize = 32;

/// The terminals of one peer shown here.
#[derive(Default)]
pub(super) struct Watched {
    /// By the id they have there: the connections here that show one, and
    /// when each lease ends.
    viewers: Mutex<BTreeMap<String, BTreeMap<u64, Instant>>>,
    /// Held while the link's topics change, so the last change is what the
    /// peer is left with.
    asking: tokio::sync::Mutex<()>,
}

impl Watched {
    /// An error when too many are shown.
    fn add(&self, terminal: &str, viewer: u64) -> Result<()> {
        let mut viewers = self.viewers.lock().unwrap();
        if !viewers.contains_key(terminal) && viewers.len() >= MAX_WATCHED {
            bail!("too many terminals of this machine are open here");
        }
        viewers
            .entry(terminal.to_owned())
            .or_default()
            .insert(viewer, Instant::now() + LEASE);
        Ok(())
    }
    fn renew(&self, terminal: &str, viewer: u64) -> bool {
        let mut viewers = self.viewers.lock().unwrap();
        let held = viewers.get_mut(terminal).and_then(|v| v.get_mut(&viewer));
        held.is_some_and(|deadline| {
            *deadline = Instant::now() + LEASE;
            true
        })
    }
    /// Whether that was its last viewer.
    fn remove(&self, terminal: &str, viewer: u64) -> bool {
        let mut viewers = self.viewers.lock().unwrap();
        let Some(held) = viewers.get_mut(terminal) else {
            return false;
        };
        let last = held.remove(&viewer).is_some() && held.is_empty();
        if last {
            viewers.remove(terminal);
        }
        last
    }
    /// Drops the viewers whose lease ended; the terminals left with none.
    fn lapse(&self, now: Instant) -> Vec<String> {
        let mut over = Vec::new();
        self.viewers.lock().unwrap().retain(|terminal, held| {
            held.retain(|_, deadline| *deadline >= now);
            if held.is_empty() {
                over.push(terminal.clone());
            }
            !held.is_empty()
        });
        over
    }
    pub(super) fn clear(&self) {
        self.viewers.lock().unwrap().clear();
    }
    fn terminals(&self) -> Vec<String> {
        self.viewers.lock().unwrap().keys().cloned().collect()
    }
    fn shows(&self, terminal: &str) -> bool {
        self.viewers.lock().unwrap().contains_key(terminal)
    }
    /// What the link asks its peer for now.
    fn topics(&self) -> BTreeSet<String> {
        let shown = self.terminals();
        let ends = [PTY_EXIT, PTY_DESYNC].map(str::to_owned);
        FORWARD_TOPICS
            .iter()
            .map(|topic| topic.to_string())
            .chain((!shown.is_empty()).then_some(ends).into_iter().flatten())
            .chain(shown.iter().map(|id| format!("{PTY_BYTES_PREFIX}{id}")))
            .collect()
    }
    /// Ask `client`'s hub for what is shown now.
    pub(super) async fn ask(&self, client: &Client) -> Result<()> {
        let _asking = self.asking.lock().await;
        client.topics(self.topics()).await
    }
    /// An event about a terminal, as it is published here: only of one that
    /// is shown, and under the key it has here.
    pub(super) fn forward(&self, peer: &str, event: &Event) -> Option<Event> {
        let key = |id: &str| self.shows(id).then(|| format!("hub:{peer}/{id}"));
        let data = event.data.as_ref()?;
        let (topic, data) = if let Some(id) = event.topic.strip_prefix(PTY_BYTES_PREFIX) {
            data.as_str()?;
            (format!("{PTY_BYTES_PREFIX}{}", key(id)?), data.clone())
        } else if matches!(event.topic.as_str(), PTY_EXIT | PTY_DESYNC) {
            let id = key(data["sessionId"].as_str()?)?;
            (event.topic.clone(), json!({"sessionId": id}))
        } else {
            return None;
        };
        Some(Event {
            hub: peer.into(),
            ..Event::new(topic, "federation", data)
        })
    }
    /// Output may have been lost between the peer and here: each viewer
    /// attaches again, which replays the screen.
    pub(super) fn desynced(&self, peer: &str) -> Vec<Event> {
        self.terminals()
            .into_iter()
            .map(|id| Event {
                hub: peer.into(),
                ..Event::new(
                    PTY_DESYNC,
                    "federation",
                    json!({"sessionId": format!("hub:{peer}/{id}")}),
                )
            })
            .collect()
    }
}

/// End what no viewer holds any more. The peer's own lease ends it as well,
/// so an unanswered call is let go.
pub(super) fn sweep(link: &Link, client: &Client) {
    let over = link.watched.lapse(Instant::now());
    if over.is_empty() {
        return;
    }
    let watched = link.watched.clone();
    let client = client.clone();
    tokio::spawn(async move {
        for terminal in over {
            // Shown again meanwhile.
            if !watched.shows(&terminal) {
                let _ = client
                    .call(
                        methods::SESSIONS_DETACH_TERMINAL,
                        json!({"sessionId": terminal}),
                    )
                    .await;
            }
        }
        let _ = watched.ask(&client).await;
    });
}

impl Routes {
    /// [`Self::forward`] for the connection `viewer` of this hub: attaching to
    /// a terminal there brings its output here for as long as it is held.
    pub async fn forward_for(
        &self,
        viewer: u64,
        peer: &str,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        if !matches!(
            method,
            methods::SESSIONS_ATTACH_TERMINAL
                | methods::SESSIONS_TERMINAL_KEEPALIVE
                | methods::SESSIONS_DETACH_TERMINAL
        ) {
            return self.forward(peer, method, params).await;
        }
        let terminal = terminal_id(params["sessionId"].as_str().unwrap_or_default())?.to_owned();
        let (watched, client) = self.linked(peer)?;
        let params = json!({"sessionId": terminal});
        match method {
            methods::SESSIONS_ATTACH_TERMINAL => {
                watched.add(&terminal, viewer)?;
                // Asked for first: the peer sends the screen as it attaches.
                let attached = match watched.ask(&client).await {
                    Ok(()) => self.forward(peer, method, params).await,
                    Err(error) => Err(error),
                };
                if attached.is_err() {
                    watched.remove(&terminal, viewer);
                    let _ = watched.ask(&client).await;
                }
                attached
            }
            methods::SESSIONS_TERMINAL_KEEPALIVE => {
                if !watched.renew(&terminal, viewer) {
                    return Ok(json!({"ok": false}));
                }
                self.forward(peer, method, params).await
            }
            _ => {
                if !watched.remove(&terminal, viewer) {
                    return Ok(json!({"ok": true}));
                }
                let detached = self.forward(peer, method, params).await;
                watched.ask(&client).await?;
                detached
            }
        }
    }
    fn linked(&self, peer: &str) -> Result<(Arc<Watched>, Client)> {
        let links = self.links.lock().unwrap();
        let link = links
            .iter()
            .find(|link| link.peer.name == peer)
            .ok_or_else(|| anyhow!("unknown federation peer"))?;
        let client = link.state.lock().unwrap().client.clone();
        let client = client
            .ok_or_else(|| anyhow!("federation peer disconnected; call was not submitted"))?;
        Ok((link.watched.clone(), client))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(id: &str) -> Event {
        Event::new(format!("{PTY_BYTES_PREFIX}{id}"), "brain", json!("aGk="))
    }
    #[test]
    fn only_a_shown_terminal_is_passed_on_and_under_its_own_key() {
        let watched = Watched::default();
        assert_eq!(watched.topics().len(), FORWARD_TOPICS.len());
        assert!(watched.forward("studio", &bytes("t1")).is_none());
        watched.add("t1", 7).unwrap();
        assert!(watched.topics().contains("pty.bytes.t1"));
        let sent = watched.forward("studio", &bytes("t1")).unwrap();
        assert_eq!(sent.topic, "pty.bytes.hub:studio/t1");
        assert_eq!(sent.hub, "studio");
        // One that was not asked for, whatever it is called there.
        assert!(watched.forward("studio", &bytes("t2")).is_none());
        assert!(watched.forward("studio", &bytes("hub:other/t1")).is_none());
        let exit = |id: &str| Event::new(PTY_EXIT, "brain", json!({"sessionId": id}));
        let ended = watched.forward("studio", &exit("t1")).unwrap();
        assert_eq!(ended.data.unwrap()["sessionId"], "hub:studio/t1");
        assert!(watched.forward("studio", &exit("t2")).is_none());
        let not_text = Event::new("pty.bytes.t1", "brain", json!({"a": 1}));
        assert!(watched.forward("studio", &not_text).is_none());
    }
    #[test]
    fn it_is_let_go_with_its_last_viewer() {
        let watched = Watched::default();
        watched.add("t1", 1).unwrap();
        watched.add("t1", 2).unwrap();
        assert!(!watched.renew("t1", 3));
        assert!(!watched.remove("t1", 3));
        assert!(!watched.remove("t1", 1));
        assert!(watched.renew("t1", 2));
        assert!(watched.lapse(Instant::now()).is_empty());
        assert_eq!(
            watched.lapse(Instant::now() + LEASE + Duration::from_secs(1)),
            ["t1"]
        );
        assert_eq!(watched.topics().len(), FORWARD_TOPICS.len());
    }
    #[test]
    fn a_peer_fills_no_more_than_its_share() {
        let watched = Watched::default();
        for n in 0..MAX_WATCHED {
            watched.add(&format!("t{n}"), 1).unwrap();
        }
        assert!(watched.add("one-more", 1).is_err());
        // Another viewer of one already shown is no further terminal.
        watched.add("t0", 2).unwrap();
    }
}
