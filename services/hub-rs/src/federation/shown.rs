//! Terminals and browsers of a linked machine, shown here one at a time.
//!
//! A link carries neither by itself. While a connection of this hub is
//! attached to a peer's terminal (`hub:<peer>/sessions.attachTerminal`), or
//! watches a browser there (`hub:<peer>/browser.watch`), the link also asks
//! that peer for what this one shows, and passes it on under the key it has
//! here (`pty.bytes.hub:<peer>/<id>`, `browser.frame.hub:<peer>/<id>`): topics
//! of their own, so nothing a peer sends can be taken for something here.
//!
//! To the peer the whole link is one viewer, so its viewers are counted here:
//! each holds a lease as it would on the peer, and the last to go ends it.
use super::*;
use crate::services::sessions::terminals::{LEASE, terminal_id};
use events::{BROWSER_CHANGED, BROWSER_FRAME_PREFIX, PTY_BYTES_PREFIX, PTY_DESYNC, PTY_EXIT};
use std::{collections::BTreeMap, time::Instant};

/// The most terminals of one peer shown at once.
const MAX_TERMINALS: usize = 32;
/// The most browsers, whose pictures are far larger.
const MAX_BROWSERS: usize = 8;

/// Who shows what, by the id it has at the peer: the connections here, and
/// when each lease ends.
#[derive(Default)]
struct Viewers(Mutex<BTreeMap<String, BTreeMap<u64, Instant>>>);

impl Viewers {
    /// Whether it is newly shown; an error when `most` are already.
    fn add(&self, id: &str, viewer: u64, most: usize) -> Result<bool> {
        let mut viewers = self.0.lock().unwrap();
        let new = !viewers.contains_key(id);
        if new && viewers.len() >= most {
            bail!("too many of this machine's terminals or browsers are open here");
        }
        viewers
            .entry(id.to_owned())
            .or_default()
            .insert(viewer, Instant::now() + LEASE);
        Ok(new)
    }
    fn renew(&self, id: &str, viewer: u64) -> bool {
        let mut viewers = self.0.lock().unwrap();
        let held = viewers.get_mut(id).and_then(|v| v.get_mut(&viewer));
        held.is_some_and(|deadline| {
            *deadline = Instant::now() + LEASE;
            true
        })
    }
    /// Whether that was its last viewer.
    fn remove(&self, id: &str, viewer: u64) -> bool {
        let mut viewers = self.0.lock().unwrap();
        let Some(held) = viewers.get_mut(id) else {
            return false;
        };
        let last = held.remove(&viewer).is_some() && held.is_empty();
        if last {
            viewers.remove(id);
        }
        last
    }
    /// Drops the viewers whose lease ended; the ids left with none.
    fn lapse(&self, now: Instant) -> Vec<String> {
        let mut over = Vec::new();
        self.0.lock().unwrap().retain(|id, held| {
            held.retain(|_, deadline| *deadline >= now);
            if held.is_empty() {
                over.push(id.clone());
            }
            !held.is_empty()
        });
        over
    }
    fn ids(&self) -> Vec<String> {
        self.0.lock().unwrap().keys().cloned().collect()
    }
    fn shows(&self, id: &str) -> bool {
        self.0.lock().unwrap().contains_key(id)
    }
}

/// What of one peer is shown here.
#[derive(Default)]
pub(super) struct Shown {
    terminals: Viewers,
    browsers: Viewers,
    /// Held while the link's topics change, so the last change is what the
    /// peer is left with.
    asking: tokio::sync::Mutex<()>,
}

impl Shown {
    pub(super) fn clear(&self) {
        self.terminals.0.lock().unwrap().clear();
        self.browsers.0.lock().unwrap().clear();
    }
    /// What the link asks its peer for now.
    fn topics(&self) -> BTreeSet<String> {
        let (terminals, browsers) = (self.terminals.ids(), self.browsers.ids());
        let mut topics: BTreeSet<_> = FORWARD_TOPICS.map(str::to_owned).into();
        if !terminals.is_empty() {
            topics.extend([PTY_EXIT, PTY_DESYNC].map(str::to_owned));
        }
        if !browsers.is_empty() {
            topics.insert(BROWSER_CHANGED.to_owned());
        }
        topics.extend(terminals.iter().map(|id| format!("{PTY_BYTES_PREFIX}{id}")));
        topics.extend({ browsers.iter() }.map(|id| format!("{BROWSER_FRAME_PREFIX}{id}")));
        topics
    }
    /// Ask `client`'s hub for what is shown now.
    pub(super) async fn ask(&self, client: &Client) -> Result<()> {
        let _asking = self.asking.lock().await;
        client.topics(self.topics()).await
    }
    /// An event about a terminal or browser, as it is published here: only of
    /// one that is shown, and under the key it has here.
    pub(super) fn forward(&self, peer: &str, event: &Event) -> Option<Event> {
        let key =
            |viewers: &Viewers, id: &str| (viewers.shows(id)).then(|| format!("hub:{peer}/{id}"));
        let topic = event.topic.as_str();
        let data = event.data.as_ref()?;
        let (topic, data) = if let Some(id) = topic.strip_prefix(PTY_BYTES_PREFIX) {
            data.as_str()?;
            let key = key(&self.terminals, id)?;
            (format!("{PTY_BYTES_PREFIX}{key}"), data.clone())
        } else if matches!(topic, PTY_EXIT | PTY_DESYNC) {
            let id = key(&self.terminals, data["sessionId"].as_str()?)?;
            (topic.to_owned(), json!({"sessionId": id}))
        } else if let Some(id) = topic.strip_prefix(BROWSER_FRAME_PREFIX) {
            data.as_object()?;
            let key = key(&self.browsers, id)?;
            (format!("{BROWSER_FRAME_PREFIX}{key}"), data.clone())
        } else if topic == BROWSER_CHANGED {
            let id = key(&self.browsers, data["sessionId"].as_str()?)?;
            let mut state = data.clone();
            state["sessionId"] = id.into();
            (topic.to_owned(), state)
        } else {
            return None;
        };
        Some(Event {
            hub: peer.into(),
            ..Event::new(topic, "federation", data)
        })
    }
    /// Output may have been lost between the peer and here: each viewer of a
    /// terminal attaches again, which replays the screen. A browser is told
    /// whole with the next renewal.
    pub(super) fn desynced(&self, peer: &str) -> Vec<Event> {
        { self.terminals.ids().into_iter() }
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
    let now = Instant::now();
    let (terminals, browsers) = (
        link.shown.terminals.lapse(now),
        link.shown.browsers.lapse(now),
    );
    if terminals.is_empty() && browsers.is_empty() {
        return;
    }
    let shown = link.shown.clone();
    let client = client.clone();
    tokio::spawn(async move {
        for (viewers, over, end) in [
            (
                &shown.terminals,
                terminals,
                methods::SESSIONS_DETACH_TERMINAL,
            ),
            (&shown.browsers, browsers, methods::BROWSER_UNWATCH),
        ] {
            for id in over {
                // Shown again meanwhile.
                if !viewers.shows(&id) {
                    let _ = client.call(end, json!({"sessionId": id})).await;
                }
            }
        }
        let _ = shown.ask(&client).await;
    });
}

impl Routes {
    /// [`Self::forward`] for the connection `viewer` of this hub: attaching to
    /// a terminal there, or watching a browser, brings what it shows here for
    /// as long as it is held.
    pub async fn forward_for(
        &self,
        viewer: u64,
        peer: &str,
        method: &str,
        mut params: Value,
    ) -> Result<Value> {
        let shows = matches!(
            method,
            methods::SESSIONS_ATTACH_TERMINAL
                | methods::SESSIONS_TERMINAL_KEEPALIVE
                | methods::SESSIONS_DETACH_TERMINAL
                | methods::BROWSER_WATCH
                | methods::BROWSER_UNWATCH
        );
        if !shows {
            return self.forward(peer, method, params).await;
        }
        let id = params["sessionId"].as_str().unwrap_or_default().trim();
        let id = terminal_id(id)?.to_owned();
        let (shown, client) = self.linked(peer)?;
        params["sessionId"] = json!(id);
        match method {
            methods::SESSIONS_ATTACH_TERMINAL | methods::BROWSER_WATCH => {
                let browser = method == methods::BROWSER_WATCH;
                let (viewers, most) = match browser {
                    true => (&shown.browsers, MAX_BROWSERS),
                    false => (&shown.terminals, MAX_TERMINALS),
                };
                let new = viewers.add(&id, viewer, most)?;
                // Asked for first: the peer sends the screen as it attaches.
                // A browser is watched again and again, to keep its lease.
                let asked = match new || !browser {
                    true => shown.ask(&client).await,
                    false => Ok(()),
                };
                let attached = match asked {
                    Ok(()) => self.forward(peer, method, params).await,
                    Err(error) => Err(error),
                };
                if attached.is_err() {
                    viewers.remove(&id, viewer);
                    let _ = shown.ask(&client).await;
                }
                attached
            }
            methods::SESSIONS_TERMINAL_KEEPALIVE => {
                if !shown.terminals.renew(&id, viewer) {
                    return Ok(json!({"ok": false}));
                }
                self.forward(peer, method, params).await
            }
            _ => {
                let viewers = match method {
                    methods::BROWSER_UNWATCH => &shown.browsers,
                    _ => &shown.terminals,
                };
                if !viewers.remove(&id, viewer) {
                    return Ok(json!({"ok": true}));
                }
                let ended = self.forward(peer, method, params).await;
                shown.ask(&client).await?;
                ended
            }
        }
    }
    fn linked(&self, peer: &str) -> Result<(Arc<Shown>, Client)> {
        let links = self.links.lock().unwrap();
        let link = links
            .iter()
            .find(|link| link.peer.name == peer)
            .ok_or_else(|| anyhow!("unknown federation peer"))?;
        let client = link.state.lock().unwrap().client.clone();
        let client = client
            .ok_or_else(|| anyhow!("federation peer disconnected; call was not submitted"))?;
        Ok((link.shown.clone(), client))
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
        let shown = Shown::default();
        assert_eq!(shown.topics().len(), FORWARD_TOPICS.len());
        assert!(shown.forward("studio", &bytes("t1")).is_none());
        shown.terminals.add("t1", 7, MAX_TERMINALS).unwrap();
        assert!(shown.topics().contains("pty.bytes.t1"));
        let sent = shown.forward("studio", &bytes("t1")).unwrap();
        assert_eq!(sent.topic, "pty.bytes.hub:studio/t1");
        assert_eq!(sent.hub, "studio");
        // One that was not asked for, whatever it is called there.
        assert!(shown.forward("studio", &bytes("t2")).is_none());
        assert!(shown.forward("studio", &bytes("hub:other/t1")).is_none());
        let exit = |id: &str| Event::new(PTY_EXIT, "brain", json!({"sessionId": id}));
        let ended = shown.forward("studio", &exit("t1")).unwrap();
        assert_eq!(ended.data.unwrap()["sessionId"], "hub:studio/t1");
        assert!(shown.forward("studio", &exit("t2")).is_none());
        let not_text = Event::new("pty.bytes.t1", "brain", json!({"a": 1}));
        assert!(shown.forward("studio", &not_text).is_none());
    }
    #[test]
    fn only_a_shown_browser_is_passed_on_and_under_its_own_key() {
        let shown = Shown::default();
        let frame = |id: &str| {
            let picture = json!({"seq": 1, "data": "jpeg"});
            Event::new(format!("{BROWSER_FRAME_PREFIX}{id}"), "hub", picture)
        };
        let changed = |id: &str| {
            let state = json!({"sessionId": id, "open": true});
            Event::new(BROWSER_CHANGED, "hub", state)
        };
        assert!(shown.forward("studio", &frame("s1")).is_none());
        // A terminal of the same session brings no browser with it.
        shown.terminals.add("s1", 7, MAX_TERMINALS).unwrap();
        assert!(shown.forward("studio", &frame("s1")).is_none());
        assert!(!shown.topics().contains(BROWSER_CHANGED));
        shown.browsers.add("s1", 7, MAX_BROWSERS).unwrap();
        assert!(shown.topics().contains("browser.frame.s1"));
        assert!(shown.topics().contains(BROWSER_CHANGED));
        let sent = shown.forward("studio", &frame("s1")).unwrap();
        assert_eq!(sent.topic, "browser.frame.hub:studio/s1");
        let state = shown.forward("studio", &changed("s1")).unwrap();
        assert_eq!(state.topic, BROWSER_CHANGED);
        assert_eq!(state.data.unwrap()["sessionId"], "hub:studio/s1");
        for other in ["s2", "_you", "hub:other/s1", ""] {
            assert!(shown.forward("studio", &frame(other)).is_none(), "{other}");
            assert!({ shown.forward("studio", &changed(other)) }.is_none());
        }
        assert!(shown.browsers.remove("s1", 7));
        assert!(shown.forward("studio", &changed("s1")).is_none());
    }
    #[test]
    fn it_is_let_go_with_its_last_viewer() {
        let shown = Shown::default();
        shown.terminals.add("t1", 1, MAX_TERMINALS).unwrap();
        shown.terminals.add("t1", 2, MAX_TERMINALS).unwrap();
        assert!(!shown.terminals.renew("t1", 3));
        assert!(!shown.terminals.remove("t1", 3));
        assert!(!shown.terminals.remove("t1", 1));
        assert!(shown.terminals.renew("t1", 2));
        assert!(shown.terminals.lapse(Instant::now()).is_empty());
        assert_eq!(
            shown
                .terminals
                .lapse(Instant::now() + LEASE + Duration::from_secs(1)),
            ["t1"]
        );
        assert_eq!(shown.topics().len(), FORWARD_TOPICS.len());
    }
    #[test]
    fn a_peer_fills_no_more_than_its_share() {
        let shown = Shown::default();
        for n in 0..MAX_TERMINALS {
            shown
                .terminals
                .add(&format!("t{n}"), 1, MAX_TERMINALS)
                .unwrap();
        }
        assert!(shown.terminals.add("one-more", 1, MAX_TERMINALS).is_err());
        // Another viewer of one already shown is no further terminal.
        shown.terminals.add("t0", 2, MAX_TERMINALS).unwrap();
    }
}
