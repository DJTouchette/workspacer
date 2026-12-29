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
    /// Held from a change of the viewers until the peer has answered for it.
    /// The peer has one lease for all of them, so one viewer's goodbye must
    /// not arrive after the next one's hello.
    turn: tokio::sync::Mutex<()>,
}

const GOODBYE: Duration = Duration::from_secs(5);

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
    fn lapses(&self, now: Instant) -> bool {
        let viewers = self.viewers.lock().unwrap();
        viewers
            .values()
            .flat_map(|held| held.values())
            .any(|deadline| *deadline < now)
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
    /// A new link: the peer dropped the leases with the last one.
    pub(super) async fn begin(&self, client: &Client) -> Result<()> {
        let _turn = self.turn.lock().await;
        self.viewers.lock().unwrap().clear();
        self.ask(client).await
    }
    /// Ask `client`'s hub for what is shown now. In a turn.
    async fn ask(&self, client: &Client) -> Result<()> {
        client.topics(self.topics()).await
    }
    async fn attach(&self, client: &Client, terminal: &str, viewer: u64) -> Result<Value> {
        let _turn = self.turn.lock().await;
        self.add(terminal, viewer)?;
        // Asked for first: the peer sends the screen as it attaches.
        let attached = match self.ask(client).await {
            Ok(()) => call(client, methods::SESSIONS_ATTACH_TERMINAL, terminal).await,
            Err(error) => Err(error),
        };
        if attached.is_err() {
            self.remove(terminal, viewer);
            let _ = self.ask(client).await;
        }
        attached
    }
    async fn detach(&self, client: &Client, terminal: &str, viewer: u64) -> Result<Value> {
        let _turn = self.turn.lock().await;
        if !self.remove(terminal, viewer) {
            return Ok(json!({"ok": true}));
        }
        // First, so that nothing more comes over while the peer answers.
        self.ask(client).await?;
        goodbye(client, terminal).await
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

async fn call(client: &Client, method: &str, terminal: &str) -> Result<Value> {
    let params = json!({"sessionId": terminal});
    client
        .call_with_timeout(method, params, forwarding_budget(method))
        .await
}

/// Not waited for long: others wait their turn, and its lease there ends too.
async fn goodbye(client: &Client, terminal: &str) -> Result<Value> {
    let ended = call(client, methods::SESSIONS_DETACH_TERMINAL, terminal);
    tokio::time::timeout(GOODBYE, ended).await?
}

/// End what no viewer holds any more. The peer's own lease ends it as well,
/// so an unanswered call is let go.
pub(super) fn sweep(link: &Link, client: &Client) {
    if !link.watched.lapses(Instant::now()) {
        return;
    }
    let watched = link.watched.clone();
    let client = client.clone();
    tokio::spawn(async move {
        // Someone else's turn: this is looked at again in a second.
        let Ok(_turn) = watched.turn.try_lock() else {
            return;
        };
        let over = watched.lapse(Instant::now());
        let _ = watched.ask(&client).await;
        for terminal in over {
            let _ = goodbye(&client, &terminal).await;
        }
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
        if method == methods::SESSIONS_TERMINAL_KEEPALIVE {
            if !watched.renew(&terminal, viewer) {
                return Ok(json!({"ok": false}));
            }
            return self
                .forward(peer, method, json!({"sessionId": terminal}))
                .await;
        }
        // Carried through even if the connection that asked goes meanwhile.
        let attach = method == methods::SESSIONS_ATTACH_TERMINAL;
        tokio::spawn(async move {
            match attach {
                true => watched.attach(&client, &terminal, viewer).await,
                false => watched.detach(&client, &terminal, viewer).await,
            }
        })
        .await?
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
