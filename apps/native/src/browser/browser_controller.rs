//! The controller's half of the browser pane: which browsers the window
//! shows (each on a lease the hub drops when it is not renewed), the calls
//! the user's input becomes, and the state the hub publishes.
use std::{collections::BTreeMap, sync::Arc, time::Duration};

use anyhow::Result;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::{Browser, Command, Go, Recordings, input};
use crate::controller::*;
use crate::kernel::{events, methods};
use crate::topology::federation::{browser_withheld, host_of};
use crate::wire::dto::{browser as dto, decode::Ack};

/// How often a shown browser's 20 second lease is renewed.
pub(crate) const RENEW: Duration = Duration::from_secs(8);
/// The most of a recording read at once. Under the bus's message limit, and
/// small enough that the first picture is not kept waiting.
const PAGE_BYTES: usize = 3 * 1024 * 1024;

/// One browser on screen.
#[derive(Debug)]
pub(crate) struct Shown {
    size: Option<(u32, u32)>,
    scale: f32,
    /// The size has not been sent to the browser there is now. It is sent
    /// once and not with every renewal: an agent that resizes the page
    /// meanwhile keeps what it set.
    size_due: bool,
    /// A watch is in flight; `again` when what it says is out of date.
    pub(crate) busy: bool,
    again: bool,
    renewed: Instant,
    /// What is said of this browser is that it may not be watched.
    unwatched: bool,
}

/// The loop's bookkeeping; the window's projection is `View::browser`.
#[derive(Debug, Default)]
pub(crate) struct Browsers {
    pub(crate) shown: BTreeMap<String, Shown>,
    /// Browsers with an input call in flight.
    input_busy: std::collections::BTreeSet<String>,
    recordings_busy: bool,
    recordings_again: bool,
}

pub(crate) enum Step {
    Listed(Result<Value>),
    Watched(String, Result<Value>),
    Navigated(String, Result<Value>),
    Input(String, Result<Value>),
    Decided(String, Result<Value>),
    Forgot(Result<Value>),
    Ended(String, Result<Value>),
    /// A page of a recording, already handed to the player.
    Page,
    /// An element, already handed to the pane.
    Picked,
    Recordings(Result<Value>),
    Deleted(Result<Value>),
}

impl ControllerLoop {
    fn browser_call(
        &mut self,
        method: &'static str,
        params: Value,
        step: impl FnOnce(Result<Value>) -> Step + Send + 'static,
    ) {
        let backend = self.backend.clone();
        let epoch = self.epoch;
        self.push_in_flight(Box::pin(async move {
            Completion::Browser(epoch, step(backend.call(method, params).await))
        }));
    }

    /// What the hub's browsers are doing, read whole.
    pub(crate) fn list_browsers(&mut self) {
        if self.view.shell.connected && self.view.may_call(methods::BROWSER_LIST) {
            self.browser_call(methods::BROWSER_LIST, json!({}), Step::Listed);
        }
    }

    /// Every browser on screen, again: the hub that held their leases may be
    /// another process now, and knows no size.
    pub(crate) fn rewatch_browsers(&mut self) {
        for shown in self.browsers.shown.values_mut() {
            shown.size_due = shown.size.is_some();
            shown.busy = false;
        }
        self.refresh_browsers();
    }

    /// The state of every browser, and a frame of those on screen.
    pub(crate) fn refresh_browsers(&mut self) {
        // Unasked only of a hub that says it has browsers.
        if self.view.shell.methods.is_some() {
            self.list_browsers();
        }
        let sessions: Vec<_> = self.browsers.shown.keys().cloned().collect();
        for session in sessions {
            self.watch_browser(&session);
        }
        if self.view.browser.recordings.is_some() {
            self.read_recordings();
        }
    }

    pub(crate) fn browsers_disconnected(&mut self) {
        // Their answers are dropped with the connection.
        self.browsers.input_busy.clear();
        self.browsers.recordings_busy = false;
        self.view.browser.deleting = false;
        for (session, shown) in &mut self.browsers.shown {
            shown.busy = false;
            // Keys typed at a page that is gone must not reach the next one.
            self.view.browser.feed.forget(session);
        }
    }

    /// The link to `host` is gone, and the leases with it: its pages stand
    /// still, and what was typed at them is not kept for another time.
    pub(crate) fn browsers_away_on(&mut self, host: &str) {
        for session in self.browsers_shown_on(host) {
            self.view.browser.feed.forget(&session);
            self.refuse(&session, None);
        }
    }

    /// It is back, or was never gone (`resync`). The new link shows nothing
    /// yet, and a page at rest sends no picture by itself.
    pub(crate) fn rewatch_browsers_on(&mut self, host: &str, resync: bool) {
        for session in self.browsers_shown_on(host) {
            if !resync && let Some(shown) = self.browsers.shown.get_mut(&session) {
                shown.size_due = shown.size.is_some();
            }
            self.watch_browser(&session);
        }
    }

    fn browsers_shown_on(&self, host: &str) -> Vec<String> {
        let shown = self.browsers.shown.keys();
        shown
            .filter(|session| host_of(session) == Some(host))
            .cloned()
            .collect()
    }

    /// `error` says that a linked machine does not let its browser be seen
    /// here (any more): then nothing of it stays on screen, or looks as if it
    /// could be used.
    fn withheld(&mut self, session: &str, error: &str) -> bool {
        let of = host_of(session).is_some_and(|host| browser_withheld(host, error));
        if of && let Some(shown) = self.browsers.shown.get_mut(session) {
            shown.unwatched = true;
            self.view.browser.feed.forget(session);
            self.dirty |= self.view.browser.browsers.remove(session).is_some();
            self.refuse(session, Some(error.to_owned()));
        }
        of
    }

    /// The link to its machine is down, which the pane says already: a call
    /// that failed for it leaves no error behind for when it is back.
    fn browser_away(&self, session: &str) -> bool {
        host_of(session).is_some_and(|host| !self.view.topology.peers.reachable(host))
    }

    /// Topics the browser pane follows.
    pub(crate) fn browser_topics(&self) -> Vec<String> {
        if !self.view.may_call(methods::BROWSER_LIST) {
            return Vec::new();
        }
        [
            events::BROWSER_CHANGED.to_owned(),
            events::BROWSER_RECORDINGS_CHANGED.to_owned(),
        ]
        .into_iter()
        .chain(
            self.browsers
                .shown
                .keys()
                .map(|session| format!("{}{session}", events::BROWSER_FRAME_PREFIX)),
        )
        .collect()
    }

    fn watch_browser(&mut self, session: &str) {
        if !self.view.shell.connected {
            return;
        }
        let Some(shown) = self.browsers.shown.get_mut(session) else {
            return;
        };
        if shown.busy {
            shown.again = true;
            return;
        }
        shown.busy = true;
        shown.again = false;
        shown.renewed = Instant::now();
        let mut params = json!({"sessionId": session, "scale": shown.scale});
        if let Some((width, height)) = shown.size
            && std::mem::take(&mut shown.size_due)
        {
            params["width"] = json!(width);
            params["height"] = json!(height);
        }
        let session = session.to_owned();
        self.browser_call(methods::BROWSER_WATCH, params, move |result| {
            Step::Watched(session, result)
        });
    }

    /// Once a second: renew what is due, and send input a full command
    /// queue kept the window from announcing.
    pub(crate) fn keep_browsers(&mut self) {
        let due: Vec<_> = self
            .browsers
            .shown
            .iter()
            .filter(|(_, shown)| shown.renewed.elapsed() >= RENEW)
            .map(|(session, _)| session.clone())
            .collect();
        for session in due {
            self.watch_browser(&session);
        }
        for session in self.view.browser.feed.with_input() {
            self.send_browser_input(&session);
        }
    }

    fn send_browser_input(&mut self, session: &str) {
        if !self.view.shell.connected || self.browsers.input_busy.contains(session) {
            return;
        }
        let events = self.view.browser.feed.take_input(session);
        if events.is_empty() {
            return;
        }
        self.browsers.input_busy.insert(session.to_owned());
        let params = json!({"sessionId": session, "events": events});
        let session = session.to_owned();
        self.browser_call(methods::BROWSER_INPUT, params, move |result| {
            Step::Input(session, result)
        });
    }

    fn read_recordings(&mut self) {
        if !self.view.shell.connected || !self.view.may_call(methods::BROWSER_RECORDINGS) {
            return;
        }
        if self.browsers.recordings_busy {
            self.browsers.recordings_again = true;
            return;
        }
        self.browsers.recordings_busy = true;
        self.browser_call(methods::BROWSER_RECORDINGS, json!({}), Step::Recordings);
    }

    pub(crate) async fn browser(&mut self, command: Command) {
        match command {
            Command::Watch {
                session,
                size,
                scale,
            } => {
                // A launch shown ahead of its receipt has no id the hub
                // knows yet.
                if self.launching(&session.as_str().into()) {
                    return;
                }
                if self.view.browser.available.is_none() {
                    self.list_browsers();
                }
                if let Some(shown) = self.browsers.shown.get_mut(&session) {
                    let resized = size != shown.size && size.is_some();
                    // Unchanged, it is asked for all the same: what shows
                    // it now is another view, which has no picture yet.
                    shown.size = size;
                    shown.size_due |= resized;
                    shown.scale = scale;
                } else {
                    self.browsers.shown.insert(
                        session.clone(),
                        Shown {
                            size,
                            scale,
                            size_due: size.is_some(),
                            busy: false,
                            again: false,
                            renewed: Instant::now(),
                            unwatched: false,
                        },
                    );
                    // Before the watch: it asks for a frame at once, and an
                    // idle page sends no other.
                    self.subscribe().await;
                }
                self.watch_browser(&session);
            }
            Command::Hide { session } => {
                if self.browsers.shown.remove(&session).is_none() {
                    return;
                }
                self.view.browser.feed.forget(&session);
                // A linked machine tells of a browser only while it is shown.
                if host_of(&session).is_some() {
                    self.dirty |= self.view.browser.browsers.remove(&session).is_some();
                    self.refuse(&session, None);
                }
                if self.view.shell.connected {
                    let backend = self.backend.clone();
                    // Fire and forget: the lease also lapses on its own.
                    tokio::spawn(async move {
                        let _ = backend
                            .call(methods::BROWSER_UNWATCH, json!({"sessionId": session}))
                            .await;
                    });
                }
                self.subscribe().await;
            }
            Command::Navigate { session, go } => {
                let mut params = json!({"sessionId": session});
                match go {
                    Go::Url(url) => params["url"] = json!(url),
                    Go::NewTab(url) => {
                        params["newTab"] = json!(true);
                        params["url"] = json!(url.as_deref().unwrap_or("about:blank"));
                    }
                    Go::Back => params["go"] = json!("back"),
                    Go::Forward => params["go"] = json!("forward"),
                    Go::Reload => params["go"] = json!("reload"),
                    Go::Tab(id) => params["tab"] = json!(id),
                    Go::CloseTab(id) => params["closeTab"] = json!(id),
                }
                self.browser_call(methods::BROWSER_NAVIGATE, params, move |result| {
                    Step::Navigated(session, result)
                });
            }
            Command::Input { session } => self.send_browser_input(&session),
            Command::Pick {
                session,
                at: (x, y),
                full,
                reply,
            } => {
                let backend = self.backend.clone();
                let epoch = self.epoch;
                self.push_in_flight(Box::pin(async move {
                    let picked = backend
                        .call(
                            methods::BROWSER_PICK,
                            json!({"sessionId": session, "x": x, "y": y, "picture": full}),
                        )
                        .await;
                    let _ = reply.try_send(match picked {
                        Ok(picked) => dto::picked(&picked)
                            .ok_or_else(|| "The hub did not say what is there.".to_owned()),
                        Err(error) => Err(error.to_string()),
                    });
                    Completion::Browser(epoch, Step::Picked)
                }));
            }
            Command::DecideSite {
                session,
                id,
                allow,
                remember,
            } => {
                // The question goes at once; a refusal brings it back.
                if let Some(state) = self.view.browser.browsers.get_mut(&session) {
                    Arc::make_mut(state).asks.retain(|ask| ask.id != id);
                    self.dirty = true;
                }
                let params = json!({
                    "sessionId": session, "id": id, "allow": allow, "remember": remember,
                });
                self.browser_call(methods::BROWSER_DECIDE_SITE, params, move |result| {
                    Step::Decided(session, result)
                });
            }
            Command::ForgetSite { site } => {
                self.browser_call(
                    methods::BROWSER_FORGET_SITE,
                    json!({"site": site}),
                    Step::Forgot,
                );
            }
            Command::End { session } => {
                let params = json!({"sessionId": session});
                self.browser_call(methods::BROWSER_END, params, move |result| {
                    Step::Ended(session, result)
                });
            }
            Command::Recordings => self.read_recordings(),
            Command::Recording { id, from, reply } => {
                let backend = self.backend.clone();
                let epoch = self.epoch;
                self.push_in_flight(Box::pin(async move {
                    let page = backend
                        .call(
                            methods::BROWSER_RECORDING,
                            json!({"id": id, "from": from, "maxBytes": PAGE_BYTES}),
                        )
                        .await;
                    let _ = reply.try_send(
                        page.map(|page| dto::recording_page(from, page))
                            .map_err(|error| error.to_string()),
                    );
                    Completion::Browser(epoch, Step::Page)
                }));
            }
            Command::DeleteRecordings { ids } => {
                self.view.browser.deleting = true;
                self.view.browser.recordings_error = None;
                self.dirty = true;
                let params = match ids {
                    Some(ids) => json!({"ids": ids}),
                    None => json!({"all": true}),
                };
                self.browser_call(methods::BROWSER_DELETE_RECORDINGS, params, Step::Deleted);
            }
        }
    }

    /// A `browser.*` event. `true` when it was one.
    pub(crate) fn browser_event(&mut self, topic: &str, data: &mut Value) -> bool {
        if let Some(session) = topic.strip_prefix(events::BROWSER_FRAME_PREFIX) {
            // Only the pane redraws for a frame, through the feed's wake.
            if self.browsers.shown.contains_key(session)
                && let Some(frame) = dto::frame(data.take())
            {
                self.view.browser.feed.push_frame(session, frame);
            }
            return true;
        }
        if topic == events::BROWSER_CHANGED {
            if let Some(state) = dto::browser(data) {
                self.adopt_browser(state);
            }
            return true;
        }
        if topic == events::BROWSER_RECORDINGS_CHANGED {
            // Read once somebody looks.
            if self.view.browser.recordings.is_some() {
                self.read_recordings();
            }
            return true;
        }
        false
    }

    fn adopt_browser(&mut self, state: Browser) {
        let session = state.session.clone();
        // One of a linked machine is told of only while it is shown: what
        // arrives after that would never be brought up to date.
        if host_of(&session).is_some() && !self.browsers.shown.contains_key(&session) {
            return;
        }
        let browsers = &mut self.view.browser.browsers;
        let was = browsers.get(&session);
        if was.is_some_and(|was| **was == state) {
            return;
        }
        let opened = state.open && !was.is_some_and(|was| was.open);
        // One that closed is forgotten, unless it says why.
        if state.open || state.error.is_some() || !state.asks.is_empty() {
            browsers.insert(session.clone(), Arc::new(state));
        } else {
            browsers.remove(&session);
        }
        self.dirty = true;
        // It opened under a pane that was already waiting: this browser has
        // neither its size nor its lease yet.
        if opened && let Some(shown) = self.browsers.shown.get_mut(&session) {
            shown.size_due = shown.size.is_some();
            self.watch_browser(&session);
        }
    }

    fn refuse(&mut self, session: &str, error: Option<String>) {
        let refused = &mut self.view.browser.refused;
        self.dirty |= match error {
            Some(error) => refused.insert(session.to_owned(), error.clone()) != Some(error),
            None => refused.remove(session).is_some(),
        };
    }

    /// Marks the view when, and only when, it changed: input settles many
    /// times a second.
    pub(crate) fn browser_done(&mut self, step: Step) {
        match step {
            Step::Listed(Ok(reply)) => {
                let listing = dto::listing(&reply);
                let browser = &mut self.view.browser;
                browser.available = Some(listing.available);
                browser.reason = listing.reason;
                browser.sites = Arc::new(listing.sites);
                // This hub's own: a linked machine's are told as they are shown.
                browser.browsers.retain(|key, _| host_of(key).is_some());
                let listed = listing.browsers.into_iter();
                let listed = listed.map(|state| (state.session.clone(), Arc::new(state)));
                browser.browsers.extend(listed);
                self.dirty = true;
            }
            Step::Listed(Err(error)) => {
                self.view.browser.available = Some(false);
                self.view.browser.reason = error.to_string();
                self.dirty = true;
            }
            Step::Watched(session, result) => {
                let Some(shown) = self.browsers.shown.get_mut(&session) else {
                    return;
                };
                shown.busy = false;
                let again = std::mem::take(&mut shown.again);
                // Whether it may be watched at all is another machine's to say.
                let refused = result.is_err() && host_of(&session).is_some();
                let was_refused = std::mem::replace(&mut shown.unwatched, refused);
                if result.is_err() {
                    // The size it carried did not arrive.
                    shown.size_due = shown.size.is_some();
                }
                match result {
                    Ok(reply) => {
                        if was_refused {
                            self.refuse(&session, None);
                        }
                        if let Some(state) = dto::browser(&reply) {
                            self.adopt_browser(state);
                        }
                    }
                    Err(error) if self.withheld(&session, &error.to_string()) => {}
                    // Nothing is open yet: that is not a failure to show.
                    Err(error) if refused || self.browser_open(&session) => {
                        self.refuse(&session, Some(error.to_string()))
                    }
                    Err(_) => {}
                }
                if again {
                    self.watch_browser(&session);
                }
            }
            Step::Navigated(session, result) => {
                let error = match result {
                    Ok(reply) => {
                        if let Some(state) = dto::browser(&reply) {
                            self.adopt_browser(state);
                        }
                        None
                    }
                    Err(error) if self.withheld(&session, &error.to_string()) => return,
                    Err(_) if self.browser_away(&session) => None,
                    Err(error) => Some(error.to_string()),
                };
                if host_of(&session).is_none() || self.browsers.shown.contains_key(&session) {
                    self.refuse(&session, error);
                }
            }
            Step::Input(session, result) => {
                self.browsers.input_busy.remove(&session);
                const LOST: &str = "Input was not delivered: ";
                match result {
                    Err(error) if self.withheld(&session, &error.to_string()) => {}
                    Err(_) if self.browser_away(&session) => {}
                    Err(error) => self.refuse(&session, Some(format!("{LOST}{error}"))),
                    Ok(_) => {
                        let lost = self.view.browser.refused.get(&session);
                        if lost.is_some_and(|error| error.starts_with(LOST)) {
                            self.refuse(&session, None);
                        }
                    }
                }
                self.send_browser_input(&session);
            }
            Step::Decided(session, result) => {
                if let Err(error) = checked(result) {
                    self.refuse(&session, Some(error.to_string()));
                }
                // The sites remembered, and the question again if it stands.
                self.list_browsers();
            }
            Step::Forgot(result) => {
                self.refuse("", checked(result).err().map(|error| error.to_string()));
                self.list_browsers();
            }
            Step::Ended(session, result) => {
                let error = checked(result).err().map(|error| error.to_string());
                if error.is_none() {
                    self.dirty |= self.view.browser.browsers.remove(&session).is_some();
                }
                self.refuse(&session, error);
            }
            Step::Page | Step::Picked => {}
            Step::Recordings(result) => {
                self.browsers.recordings_busy = false;
                match result {
                    Ok(reply) => {
                        let read = dto::recordings(&reply);
                        self.view.browser.recordings_error = None;
                        self.view.browser.recordings = Some(Arc::new(read));
                    }
                    Err(error) => {
                        self.view.browser.recordings_error = Some(error.to_string());
                        self.view
                            .browser
                            .recordings
                            .get_or_insert_with(|| Arc::new(Recordings::default()));
                    }
                }
                self.dirty = true;
                if std::mem::take(&mut self.browsers.recordings_again) {
                    self.read_recordings();
                }
            }
            Step::Deleted(result) => {
                self.view.browser.deleting = false;
                self.view.browser.recordings_error =
                    checked(result).err().map(|error| error.to_string());
                self.dirty = true;
                self.read_recordings();
            }
        }
    }

    fn browser_open(&self, session: &str) -> bool {
        self.view.browser.browser(session).is_some_and(|b| b.open)
    }
}

fn checked(result: Result<Value>) -> Result<()> {
    Ack::parse(&result?).check("The hub refused.")
}

/// Input for `session`, from the window: queued, and announced when nothing
/// was waiting. `false` when the hub is too far behind to take more.
pub fn send_input(
    controller: &Controller,
    feed: &super::feed::Feed,
    session: &str,
    event: input::Input,
) -> bool {
    match feed.push_input(session, event) {
        // A full command queue is no loss: the loop looks once a second.
        Ok(true) => {
            let _ = controller.command(crate::controller::Command::Browser(Command::Input {
                session: session.to_owned(),
            }));
            true
        }
        Ok(false) => true,
        Err(super::feed::Behind) => false,
    }
}
