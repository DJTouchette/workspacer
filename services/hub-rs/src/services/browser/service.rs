//! The hub's browsers over one Chromium: starting and ending both, what
//! Chromium reports, live frames, and who watches.
use super::{
    cdp::{self, Cdp},
    chromium, pick, recordings,
    sites::{self, Own, Verdict},
    world::{Admission, Browser, Held, Running, Tab, Viewport, World, YOU, refusal},
};
use crate::{
    Handle,
    protocol::Event,
    services::{sessions::roster, shell::config::Config},
};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use claudemon::daemon::embedded::{EmbeddedClient, Status};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};
use workspacer_kernel::events;

/// Waits and switches a test shortens or adds. Not configuration: nothing
/// reads it from a file or a call.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct Tuning {
    /// No browser at all, for a test that answers `browser.*` itself.
    pub off: bool,
    pub switches: Vec<String>,
    pub lease: Duration,
    /// How long an agent's call waits for the user to allow a Site. An
    /// agent's CLI gives up on a tool after a minute and calls that a
    /// failure, so the answer comes sooner; the question stays open.
    pub ask_wait: Duration,
    pub idle_exit: Duration,
    /// How long after its Session ended a Browser closes, so a restart of the
    /// same Session keeps it.
    pub ended: Duration,
}
impl Default for Tuning {
    fn default() -> Self {
        Self {
            off: false,
            switches: Vec::new(),
            lease: Duration::from_secs(20),
            ask_wait: Duration::from_secs(45),
            idle_exit: Duration::from_secs(600),
            ended: Duration::from_secs(5),
        }
    }
}

/// A run's recording ends this long after the agent's last action.
const RUN_ENDS: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_secs(1);
const TABS: usize = 20;
const STARTED: Duration = Duration::from_secs(20);
const JPEG_QUALITY: u32 = 80;
/// Frames of a wrong size that are passed over before one is shown anyway.
const MISFITS: u32 = 10;

/// What the service needs of the hub.
pub(super) struct Host {
    pub hub: Handle,
    pub rows: crate::services::Rows,
    pub config: Option<Arc<Config>>,
    pub config_dir: Option<PathBuf>,
    /// The open questions, on their sessions' rows.
    pub asks: Arc<super::asks::Asks>,
    pub engine: Option<EmbeddedClient>,
    pub listeners: Vec<SocketAddr>,
    /// None: this hub keeps no files, so no recordings.
    pub recordings: Option<Arc<recordings::Store>>,
    pub tuning: Tuning,
}

/// A frame on its way to the watchers.
struct Shot {
    cdp: Arc<Cdp>,
    session: String,
    /// Chromium's number for it, to say it arrived.
    number: Value,
    data: String,
}

pub struct Browsers {
    pub(super) host: Host,
    pub(super) sites: sites::Store,
    /// The boards this hub shows, set once it has opened them.
    pub(super) boards: std::sync::OnceLock<Arc<crate::services::boards::Boards>>,
    world: Mutex<World>,
    /// What no page may reach, as Chromium was last started with.
    own: Mutex<Option<Arc<Own>>>,
    /// Counts changes, so a waiting call looks again.
    changes: watch::Sender<u64>,
    /// One start at a time.
    starting: tokio::sync::Mutex<()>,
    outbox: mpsc::UnboundedSender<Event>,
    /// One way for all frames, so that none overtakes a newer one. None: the
    /// latest again.
    shots: mpsc::UnboundedSender<(String, Option<Shot>)>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    waiting: Mutex<Option<Waiting>>,
    closing: AtomicBool,
}
/// The receiving ends, until the tasks that read them start.
type Waiting = (
    mpsc::UnboundedReceiver<Event>,
    mpsc::UnboundedReceiver<(String, Option<Shot>)>,
);

/// Where a Session stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Listed {
    Running,
    Ended,
    Unknown,
}

impl Browsers {
    pub(super) fn new(host: Host) -> Arc<Self> {
        let (outbox, events) = mpsc::unbounded_channel();
        let (shots, frames) = mpsc::unbounded_channel();
        let path = host
            .config_dir
            .as_ref()
            .map(|directory| directory.join("browser-sites.json"));
        Arc::new(Self {
            sites: sites::Store::open(path),
            boards: Default::default(),
            host,
            world: Mutex::new(World::default()),
            own: Mutex::new(None),
            changes: watch::channel(0).0,
            starting: tokio::sync::Mutex::new(()),
            outbox,
            shots,
            tasks: Mutex::new(Vec::new()),
            waiting: Mutex::new(Some((events, frames))),
            closing: AtomicBool::new(false),
        })
    }

    /// Start the tasks that publish and tidy. Needs the async runtime.
    pub(super) fn start(self: &Arc<Self>) {
        let Some((mut events, mut frames)) = self
            .waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return;
        };
        let hub = self.host.hub.clone();
        let publisher = tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                if hub.publish_wait(event).await.is_err() {
                    break;
                }
            }
        });
        let weak = Arc::downgrade(self);
        let pump = tokio::spawn(async move {
            while let Some((key, shot)) = frames.recv().await {
                let Some(service) = weak.upgrade() else { break };
                match shot {
                    Some(shot) => service.hand_on(&key, shot).await,
                    None => service.hand_on_again(&key).await,
                }
            }
        });
        let weak = Arc::downgrade(self);
        let sweeper = tokio::spawn(async move {
            let mut tick = tokio::time::interval(TICK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let Some(service) = weak.upgrade() else { break };
                service.sweep(Instant::now());
            }
        });
        self.tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend([publisher, pump, sweeper]);
    }

    /// End every browser and Chromium with them; the profile is gone when
    /// this returns.
    pub(crate) async fn close(&self) {
        self.closing.store(true, Ordering::Release);
        let tasks: Vec<_> = self
            .tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect();
        for task in tasks {
            task.abort();
            let _ = task.await;
        }
        // One still starting sees `closing` and ends what it started.
        let _starting = self.starting.lock().await;
        // Runs being recorded end first: their last frames are written while
        // Chromium is stopped.
        let running = {
            let mut world = self.world();
            for browser in world.browsers.values_mut() {
                browser.reset();
            }
            world.browsers.clear();
            world.running.take()
        };
        self.bump();
        let _ = tokio::task::spawn_blocking(move || drop(running)).await;
    }

    pub(super) fn recordings(&self) -> Option<&Arc<recordings::Store>> {
        self.host.recordings.as_ref()
    }

    pub(super) fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn bump(&self) {
        self.changes.send_modify(|count| *count += 1);
    }

    /// Look at the world until `look` finds what it wants, or `limit` passes.
    pub(super) async fn until<T>(
        &self,
        limit: Duration,
        mut look: impl FnMut(&mut World) -> Option<T>,
    ) -> Option<T> {
        let mut changes = self.changes.subscribe();
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            changes.mark_unchanged();
            if let Some(found) = look(&mut self.world()) {
                return Some(found);
            }
            tokio::time::timeout_at(deadline, changes.changed())
                .await
                .ok()?
                .ok()?;
        }
    }

    /// This hub's own listeners, which no page may reach.
    pub(super) fn own(&self) -> Arc<Own> {
        let known = self.own.lock().unwrap_or_else(PoisonError::into_inner);
        known
            .clone()
            .unwrap_or_else(|| Arc::new(self.look_at_own()))
    }
    fn look_at_own(&self) -> Own {
        let mut ports: Vec<u16> = self.host.listeners.iter().map(SocketAddr::port).collect();
        if let Some(engine) = &self.host.engine
            && let Status::Ready(ready) = &*engine.status().borrow()
        {
            ports.extend([ready.hook_addr.port(), ready.api_addr.port()]);
        }
        ports.sort_unstable();
        ports.dedup();
        Own {
            ports,
            addresses: sites::machine_addresses(),
        }
    }

    /// The user wants no questions (`browser.allowAllSites`). Anything but
    /// `true` asks.
    fn allows_all(&self) -> bool {
        let config = self.host.config.as_ref();
        config.is_some_and(|config| config.get()["browser"]["allowAllSites"] == true)
    }
    /// The user's answer about a Site: the one they gave for good, or else
    /// the one they gave for all. What is never loaded does not come here.
    fn remembered(&self, site: &str) -> Option<bool> {
        self.sites
            .answer(site)
            .or_else(|| self.allows_all().then_some(true))
    }

    fn program(&self) -> Result<PathBuf> {
        let configured = self
            .host
            .config
            .as_ref()
            .and_then(|config| config.get()["browser"]["path"].as_str().map(str::to_owned));
        chromium::find(&configured.unwrap_or_default())
    }
    /// Why this machine cannot open a browser, if it cannot.
    pub(super) fn unavailable(&self) -> Option<String> {
        self.program().err().map(|error| format!("{error:#}"))
    }

    pub(super) fn listed(&self, session: &str) -> Listed {
        let rows = self
            .host
            .rows
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        match rows.get(session) {
            Some(row) if roster::ended(row) => Listed::Ended,
            Some(_) => Listed::Running,
            None => Listed::Unknown,
        }
    }

    // ---- What clients are told ----

    /// Publish `key`'s state if it changed, and wake whoever waits.
    pub(super) fn changed(&self, key: &str) {
        self.tell(&mut self.world(), key);
        self.bump();
    }
    fn tell(&self, world: &mut World, key: &str) {
        let Some(browser) = world.browsers.get_mut(key) else {
            return;
        };
        if key != YOU {
            self.host.asks.set(key, browser.asks.first());
        }
        let state = browser.state(key, Instant::now());
        if state != browser.told {
            browser.told = state.clone();
            let _ = self
                .outbox
                .send(Event::new(events::BROWSER_CHANGED, "hub", state));
        }
    }
    pub(super) fn state(&self, key: &str) -> Value {
        match self.world().browsers.get(key) {
            Some(browser) => browser.state(key, Instant::now()),
            None => Browser::default().state(key, Instant::now()),
        }
    }

    /// Hand a frame to the watchers and the recorder, then tell Chromium it
    /// may send the next one: a busy hub slows Chromium down.
    async fn hand_on(self: &Arc<Self>, key: &str, shot: Shot) {
        let recorded = self
            .world()
            .browsers
            .get(key)
            .is_some_and(|browser| browser.recording().is_some());
        let jpeg = recorded
            .then(|| {
                base64::engine::general_purpose::STANDARD
                    .decode(&shot.data)
                    .ok()
            })
            .flatten();
        let event = {
            let mut world = self.world();
            world.browsers.get_mut(key).and_then(|browser| {
                // One from before a change of tab is not what is shown now.
                if browser.casting != shot.session {
                    return None;
                }
                // What Chromium says of a frame's size can be of its window,
                // for a moment after a change.
                let Viewport { width, height, .. } = browser.viewport;
                if browser.frame.is_none()
                    && browser.misfits < MISFITS
                    && !fits(&shot.data, browser.viewport)
                {
                    // The first after a change can still be of a window on its
                    // way to its size. Ask again: a page at rest sends no other.
                    browser.misfits += 1;
                    let (service, key) = (self.clone(), key.to_owned());
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        service.recast(&key);
                    });
                    return None;
                }
                browser.misfits = 0;
                if let (Some(recorder), Some(jpeg)) = (browser.recording(), jpeg) {
                    recorder.frame(jpeg.into(), width, height);
                }
                browser.frame = Some(json!({
                    "seq": 0,
                    "tab": browser.active,
                    "width": width,
                    "height": height,
                    "data": shot.data,
                }));
                browser.frame_at = Some(Instant::now());
                browser.watched().then(|| frame_event(key, browser))?
            })
        };
        if let Some(event) = event {
            let _ = self.host.hub.publish_wait(event).await;
        }
        shot.cdp.notify(
            &shot.session,
            "Page.screencastFrameAck",
            json!({"sessionId": shot.number}),
        );
    }

    /// Send the latest frame again: a new watcher of an idle page gets no
    /// other, and one whose connection was slow may have missed it.
    pub(super) fn repeat_frame(&self, key: &str) {
        let _ = self.shots.send((key.to_owned(), None));
    }
    async fn hand_on_again(&self, key: &str) {
        let event = self
            .world()
            .browsers
            .get_mut(key)
            .and_then(|browser| frame_event(key, browser));
        if let Some(event) = event {
            let _ = self.host.hub.publish_wait(event).await;
        }
    }

    // ---- Chromium ----

    /// The running Chromium, for a call to one of its tabs.
    pub(super) fn cdp(&self) -> Result<Arc<Cdp>> {
        self.world()
            .running
            .as_ref()
            .map(|running| running.cdp.clone())
            .ok_or_else(|| cdp::Gone.into())
    }

    /// The running Chromium, started when there is none.
    async fn chromium(self: &Arc<Self>) -> Result<Arc<Cdp>> {
        let _starting = self.starting.lock().await;
        if self.closing.load(Ordering::Acquire) {
            bail!("Workspacer is closing.");
        }
        if let Ok(cdp) = self.cdp() {
            return Ok(cdp);
        }
        let program = self.program()?;
        let own = Arc::new(self.look_at_own());
        *self.own.lock().unwrap_or_else(PoisonError::into_inner) = Some(own.clone());
        let mut switches = vec![format!(
            "--host-resolver-rules={}",
            sites::resolver_rules(&own)
        )];
        // Chromium reads only the last of a repeated switch.
        for switch in &self.host.tuning.switches {
            match switch.strip_prefix("--host-resolver-rules=") {
                Some(rules) => switches[0] = format!("{},{rules}", switches[0]),
                None => switches.push(switch.clone()),
            }
        }
        let started = Instant::now();
        let (process, pipes) =
            tokio::task::spawn_blocking(move || chromium::Process::launch(&program, &switches))
                .await??;
        let (cdp, mut reported) = Cdp::start(pipes.reader, pipes.writer)?;
        if let Err(error) = Self::prepare_chromium(&cdp).await {
            // Its last words come on another pipe, a moment later.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let said = process.last_words();
            let _ = tokio::task::spawn_blocking(move || drop(process)).await;
            if said.is_empty() {
                return Err(error.context("The browser did not start"));
            }
            bail!("The browser did not start. It said:\n{said}");
        }
        tracing::info!(
            pid = process.pid(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "browser started"
        );
        let generation = {
            let mut world = self.world();
            world.generations += 1;
            let generation = world.generations;
            world.open_at = Some(Instant::now());
            world.running = Some(Running {
                cdp: cdp.clone(),
                _process: process,
                generation,
            });
            generation
        };
        let weak = Arc::downgrade(self);
        let on = cdp.clone();
        tokio::spawn(async move {
            while let Some(event) = reported.recv().await {
                let Some(service) = weak.upgrade() else {
                    return;
                };
                service.reported(&on, event);
            }
            if let Some(service) = weak.upgrade() {
                service.gone(generation).await;
            }
        });
        Ok(cdp)
    }

    /// Every page, whoever opens it, starts paused and attached, so that
    /// nothing loads before its requests are watched ([`Self::guard`]).
    /// Workers are left alone: they load nothing on their own.
    async fn prepare_chromium(cdp: &Cdp) -> Result<()> {
        let pages = json!([{"type": "page"}, {"exclude": true}]);
        cdp.call_within("", "Browser.getVersion", json!({}), STARTED)
            .await?;
        cdp.call(
            "",
            "Target.setDiscoverTargets",
            json!({"discover": true, "filter": pages}),
        )
        .await?;
        cdp.call(
            "",
            "Target.setAutoAttach",
            json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true, "filter": pages}),
        )
        .await?;
        Ok(())
    }

    /// Chromium ended by itself.
    async fn gone(&self, generation: u64) {
        let (running, keys) = {
            let mut world = self.world();
            if world
                .running
                .as_ref()
                .is_none_or(|running| running.generation != generation)
            {
                return;
            }
            let running = world.running.take();
            let mut keys = Vec::new();
            for (key, browser) in &mut world.browsers {
                if browser.is_open() {
                    let sites = (
                        std::mem::take(&mut browser.allowed),
                        std::mem::take(&mut browser.refused),
                    );
                    browser.reset();
                    // The user's answers were for this Browser, which goes on
                    // when its page is opened again.
                    (browser.allowed, browser.refused) = sites;
                    browser.error =
                        "The browser stopped unexpectedly. Open the page again to go on.".into();
                    keys.push(key.clone());
                }
            }
            (running, keys)
        };
        tracing::warn!("the browser stopped unexpectedly");
        for key in keys {
            self.changed(&key);
        }
        self.bump();
        let _ = tokio::task::spawn_blocking(move || drop(running)).await;
    }

    // ---- Browsers and tabs ----

    /// Open `key`'s Browser, with a tab, if it is not.
    pub(super) async fn open_browser(self: &Arc<Self>, key: &str) -> Result<()> {
        let cdp = self.chromium().await?;
        // One caller makes it; the start lock is free again by now.
        let _making = self.starting.lock().await;
        let open = {
            let mut world = self.world();
            let browser = world.browsers.entry(key.to_owned()).or_default();
            browser.used = Some(Instant::now());
            browser.is_open() && !browser.tabs.is_empty()
        };
        if open {
            return Ok(());
        }
        let context = self
            .world()
            .browsers
            .get(key)
            .and_then(|browser| browser.context.clone());
        if context.is_none() {
            let made = cdp
                .call(
                    "",
                    "Target.createBrowserContext",
                    json!({"disposeOnDetach": true}),
                )
                .await?;
            let context = made["browserContextId"]
                .as_str()
                .context("the browser gave no context")?
                .to_owned();
            cdp.call(
                "",
                "Browser.setDownloadBehavior",
                json!({"behavior": "deny", "browserContextId": context, "eventsEnabled": true}),
            )
            .await?;
            let mut world = self.world();
            let browser = world.browsers.entry(key.to_owned()).or_default();
            browser.context = Some(context);
            browser.error.clear();
        }
        self.new_tab(key).await?;
        Ok(())
    }

    /// A new active tab, empty and ready. Answers its session.
    pub(super) async fn new_tab(self: &Arc<Self>, key: &str) -> Result<String> {
        let cdp = self.cdp()?;
        let context = {
            let world = self.world();
            let browser = world.browsers.get(key);
            if browser.is_some_and(|browser| browser.tabs.len() >= TABS) {
                bail!("{TABS} tabs are open, which is the most. Close one first.");
            }
            browser
                .and_then(|browser| browser.context.clone())
                .ok_or(cdp::Gone)?
        };
        // A window each: a tab behind another in one window draws nothing.
        let made = cdp
            .call(
                "",
                "Target.createTarget",
                json!({"url": "about:blank", "browserContextId": context, "newWindow": true}),
            )
            .await?;
        let target = made["targetId"].as_str().unwrap_or_default().to_owned();
        self.until(cdp::CALL, |world| {
            let browser = world.browsers.get(key)?;
            browser
                .tabs
                .iter()
                .find(|tab| tab.target == target && tab.ready)
                .map(|tab| tab.session.clone())
        })
        .await
        .ok_or_else(|| anyhow!("The browser did not open a new tab. Try again."))
    }

    /// Make a tab the active one.
    pub(super) fn show_tab(self: &Arc<Self>, key: &str, tab: &str) -> Result<()> {
        let cdp = self.cdp()?;
        let target = {
            let mut world = self.world();
            let browser = world.browsers.get_mut(key).ok_or(cdp::Gone)?;
            let Some(found) = browser.tabs.iter().find(|row| row.id == tab) else {
                let open: Vec<&str> = browser.tabs.iter().map(|tab| tab.id.as_str()).collect();
                bail!(
                    "There is no tab {tab}. The open tabs are {}.",
                    open.join(", ")
                );
            };
            let target = found.target.clone();
            browser.active = tab.to_owned();
            target
        };
        cdp.notify("", "Target.activateTarget", json!({"targetId": target}));
        self.fit(key);
        self.cast(key);
        self.changed(key);
        Ok(())
    }

    /// Close a tab; the last one takes the Browser with it.
    pub(super) async fn close_tab(self: &Arc<Self>, key: &str, tab: &str) -> Result<()> {
        let target = {
            let world = self.world();
            let browser = world.browsers.get(key).ok_or(cdp::Gone)?;
            let found = browser.tabs.iter().find(|row| row.id == tab);
            let target = found
                .map(|tab| tab.target.clone())
                .ok_or_else(|| anyhow!("There is no tab {tab}."))?;
            (browser.tabs.len() > 1).then_some(target)
        };
        match target {
            Some(target) => {
                self.cdp()?
                    .call("", "Target.closeTarget", json!({"targetId": target}))
                    .await?;
                self.lost(&target);
            }
            None => self.end(key).await,
        }
        Ok(())
    }

    /// Close `key`'s Browser with its cookies, storage and recording.
    pub(super) async fn end(&self, key: &str) {
        let context = self.forget(key);
        if let (Some(context), Ok(cdp)) = (context, self.cdp()) {
            let _ = cdp
                .call(
                    "",
                    "Target.disposeBrowserContext",
                    json!({"browserContextId": context}),
                )
                .await;
        }
    }
    /// The part of [`Self::end`] that does not wait: Chromium's context.
    fn forget(&self, key: &str) -> Option<String> {
        let context = {
            let mut world = self.world();
            let browser = world.browsers.get_mut(key)?;
            let context = browser.context.take();
            browser.typed = Default::default();
            if context.is_some() {
                browser.reset();
            }
            self.tell(&mut world, key);
            context
        };
        self.bump();
        context
    }

    /// A page has begun: watch its requests, then let it run.
    fn attached(self: &Arc<Self>, cdp: &Arc<Cdp>, params: &Value) {
        let info = &params["targetInfo"];
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let (target, session) = (text(&info["targetId"]), text(&params["sessionId"]));
        let context = text(&info["browserContextId"]);
        let popup = info["openerId"].is_string();
        let key = {
            let mut world = self.world();
            let found = world
                .browsers
                .iter_mut()
                .find(|(_, browser)| browser.context.as_deref() == Some(&context));
            let Some((key, browser)) = found else {
                // No Browser of ours: nothing may run there.
                cdp.notify("", "Target.closeTarget", json!({"targetId": target}));
                return;
            };
            if browser.tabs.len() >= TABS {
                browser.note(format!(
                    "The page tried to open another tab, but {TABS} are open already."
                ));
                cdp.notify("", "Target.closeTarget", json!({"targetId": target}));
                return;
            }
            let id = browser.new_tab_id();
            if popup {
                browser.note(format!("The page opened a new tab, {id}, now active."));
            }
            browser.active = id.clone();
            browser
                .tabs
                .push(Tab::new(id, target.clone(), session.clone(), String::new()));
            key.clone()
        };
        let service = self.clone();
        let cdp = cdp.clone();
        tokio::spawn(async move {
            if let Err(error) = service.guard(&cdp, &key, &target, &session, popup).await {
                if !error.is::<cdp::Gone>() {
                    tracing::warn!("a browser tab did not open: {error:#}");
                }
                // Without its guards it must not run.
                cdp.notify("", "Target.closeTarget", json!({"targetId": target}));
                service.lost(&target);
            }
        });
    }

    async fn guard(
        self: &Arc<Self>,
        cdp: &Arc<Cdp>,
        key: &str,
        target: &str,
        session: &str,
        popup: bool,
    ) -> Result<()> {
        // Every request passes the hub: documents for the Site question, and
        // the rest so that one that asks for a password (a 401) is answered
        // instead of waiting for a window nobody sees.
        cdp.call(
            session,
            "Fetch.enable",
            json!({"patterns": [{"urlPattern": "*"}], "handleAuthRequests": true}),
        )
        .await?;
        let viewport = self
            .world()
            .browsers
            .get(key)
            .map(|browser| browser.viewport)
            .unwrap_or_default();
        place_window(cdp, target, viewport).await;
        let on = |method: &'static str, params: Value| cdp.call(session, method, params);
        // Sent in this order, and only then waited for: the tab of a link
        // with `target=_blank` answers most of these once it may run, so
        // whoever waits before letting it run waits for ever.
        tokio::try_join!(
            biased;
            on("Page.enable", json!({})),
            on("Inspector.enable", json!({})),
            on("Runtime.enable", json!({})),
            on("Log.enable", json!({})),
            on(
                "Network.enable",
                json!({"maxTotalBufferSize": 1_000_000, "maxResourceBufferSize": 1_000_000})
            ),
            on(
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled": true})
            ),
            on(
                "Page.setInterceptFileChooserDialog",
                json!({"enabled": true})
            ),
            on("Emulation.setDeviceMetricsOverride", metrics(viewport)),
            on("Runtime.addBinding", pick::listen()),
            on("Page.addScriptToEvaluateOnNewDocument", pick::remember()),
            on("Runtime.runIfWaitingForDebugger", json!({})),
        )?;
        if popup {
            // Whoever waits for its page must see that one is coming. A
            // window opened empty has none.
            self.until(Duration::from_millis(300), |world| {
                let (_, browser) = world.owner(session)?;
                let tab = browser.tab(session)?;
                (tab.loading || tab.parsed || tab.held.is_some()).then_some(())
            })
            .await;
        }
        {
            let mut world = self.world();
            let tab = world
                .browsers
                .get_mut(key)
                .and_then(|browser| browser.tab(session))
                .ok_or(cdp::Gone)?;
            tab.ready = true;
            tab.viewport = Some(viewport);
        }
        cdp.notify("", "Target.activateTarget", json!({"targetId": target}));
        self.fit(key);
        self.cast(key);
        self.changed(key);
        Ok(())
    }

    /// A tab is gone, whoever closed it.
    fn lost(self: &Arc<Self>, target: &str) {
        let (key, next, empty) = {
            let mut world = self.world();
            let Some((key, browser)) = world
                .browsers
                .iter_mut()
                .find(|(_, browser)| browser.tabs.iter().any(|tab| tab.target == target))
            else {
                return;
            };
            let at = browser
                .tabs
                .iter()
                .position(|tab| tab.target == target)
                .unwrap_or_default();
            let gone = browser.tabs.remove(at);
            if browser.casting == gone.session {
                browser.casting.clear();
                browser.frame = None;
            }
            browser.drop_idle_asks("");
            // The one before it takes its place, as in any browser.
            let next = (browser.active == gone.id)
                .then(|| browser.tabs.get(at.saturating_sub(1)))
                .flatten()
                .map(|tab| tab.id.clone());
            (key.clone(), next, browser.tabs.is_empty())
        };
        if empty {
            let service = self.clone();
            tokio::spawn(async move { service.end(&key).await });
        } else if next.is_none_or(|next| self.show_tab(&key, &next).is_err()) {
            self.changed(&key);
        }
    }

    // ---- Size and frames ----

    /// Give the active tab the Browser's viewport, if it has another.
    pub(super) fn fit(self: &Arc<Self>, key: &str) {
        {
            let mut world = self.world();
            let Some(browser) = world.browsers.get_mut(key) else {
                return;
            };
            let wanted = browser.viewport;
            if browser.fitting
                || browser
                    .active()
                    .is_none_or(|tab| !tab.ready || tab.viewport == Some(wanted))
            {
                return;
            }
            browser.fitting = true;
        }
        let service = self.clone();
        let key = key.to_owned();
        tokio::spawn(async move {
            // A window being dragged asks for many sizes; only the latest
            // counts by the time one is done.
            loop {
                let (cdp, target, session, wanted) = {
                    let mut world = service.world();
                    let cdp = world.running.as_ref().map(|running| running.cdp.clone());
                    let Some(browser) = world.browsers.get_mut(&key) else {
                        return;
                    };
                    let wanted = browser.viewport;
                    match (cdp, browser.active()) {
                        (Some(cdp), Some(tab)) if tab.ready && tab.viewport != Some(wanted) => {
                            let (target, session) = (tab.target.clone(), tab.session.clone());
                            // Frames are cut to the size asked for when they
                            // start, and those in between are of neither.
                            if browser.casting == session {
                                cdp.notify(&session, "Page.stopScreencast", json!({}));
                                browser.casting.clear();
                                browser.frame = None;
                            }
                            (cdp, target, session, wanted)
                        }
                        _ => {
                            browser.fitting = false;
                            break;
                        }
                    }
                };
                let done = lay_out(&cdp, &target, &session, wanted).await;
                let mut world = service.world();
                let Some(browser) = world.browsers.get_mut(&key) else {
                    return;
                };
                if done.is_err() {
                    browser.fitting = false;
                    break;
                }
                if let Some(tab) = browser.tab(&session) {
                    tab.viewport = Some(wanted);
                }
            }
            service.cast(&key);
            service.bump();
        });
    }

    /// Have Chromium send frames of the active tab while someone watches or
    /// a run is recorded, and of nothing otherwise.
    pub(super) fn cast(&self, key: &str) {
        let mut world = self.world();
        let Some(cdp) = world.running.as_ref().map(|running| running.cdp.clone()) else {
            return;
        };
        let Some(browser) = world.browsers.get_mut(key) else {
            return;
        };
        let wanted = browser.watched() || browser.recorder.is_some();
        let session = browser
            .active()
            .filter(|tab| wanted && tab.ready)
            .map(|tab| tab.session.clone())
            .unwrap_or_default();
        if browser.casting == session {
            return;
        }
        if !browser.casting.is_empty() {
            cdp.notify(&browser.casting, "Page.stopScreencast", json!({}));
        }
        browser.frame = None;
        browser.casting = session;
        if !browser.casting.is_empty() {
            let Viewport {
                width,
                height,
                scale,
            } = browser.viewport;
            let pixels = |css: u32| (f64::from(css) * scale).round() as u32;
            cdp.notify(
                &browser.casting,
                "Page.startScreencast",
                json!({
                    "format": "jpeg",
                    "quality": JPEG_QUALITY,
                    "maxWidth": pixels(width),
                    "maxHeight": pixels(height),
                }),
            );
        }
    }

    /// A client that was busy skips frames. Of a page at rest no other comes,
    /// so its last one is sent once more.
    fn at_rest(&self, key: &str, now: Instant) {
        let due = self
            .world()
            .browsers
            .get_mut(key)
            .filter(|browser| browser.watched())
            .and_then(|browser| {
                browser
                    .frame_at
                    .take_if(|at| now.saturating_duration_since(*at) >= TICK / 2)
            });
        if due.is_some() {
            self.repeat_frame(key);
        }
    }

    /// Start the frames over, unless a good one came meanwhile.
    fn recast(&self, key: &str) {
        {
            let mut world = self.world();
            let cdp = world.running.as_ref().map(|running| running.cdp.clone());
            let Some(browser) = world.browsers.get_mut(key) else {
                return;
            };
            if browser.frame.is_some() || browser.casting.is_empty() {
                return;
            }
            if let Some(cdp) = cdp {
                cdp.notify(&browser.casting, "Page.stopScreencast", json!({}));
            }
            browser.casting.clear();
        }
        self.cast(key);
    }

    // ---- What Chromium reports ----

    fn reported(self: &Arc<Self>, cdp: &Arc<Cdp>, event: cdp::Event) {
        let cdp::Event {
            session,
            method,
            mut params,
        } = event;
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        match method.as_str() {
            "Target.attachedToTarget" => return self.attached(cdp, &params),
            "Target.targetDestroyed" => return self.lost(&text(&params["targetId"])),
            "Browser.downloadWillBegin" => return self.download(&params),
            "Fetch.requestPaused" => return self.paused(cdp, &session, &params),
            "Fetch.authRequired" => {
                // Nobody is asked for a password: the page shows its 401.
                return cdp.notify(
                    &session,
                    "Fetch.continueWithAuth",
                    json!({"requestId": params["requestId"], "authChallengeResponse": {"response": "CancelAuth"}}),
                );
            }
            "Page.screencastFrame" => {
                let Value::String(data) = params["data"].take() else {
                    return;
                };
                let number = params["sessionId"].take();
                let shot = Shot {
                    cdp: cdp.clone(),
                    number,
                    data,
                    session: session.clone(),
                };
                let key = self.world().owner(&session).map(|(key, _)| key.clone());
                if let Some(key) = key {
                    let _ = self.shots.send((key, Some(shot)));
                }
                return;
            }
            _ => {}
        }

        let mut world = self.world();
        let Some((key, browser)) = world.owner(&session) else {
            return;
        };
        let key = key.clone();
        let mut note = None;
        let mut look = false;
        let Some(tab) = browser.tab(&session) else {
            return;
        };
        let top = tab.target.clone();
        let main = |frame: &Value| frame.as_str() == Some(top.as_str());
        match method.as_str() {
            "Page.frameStartedLoading" if main(&params["frameId"]) => {
                tab.loading = true;
                tab.expected = false;
                tab.parsed = false;
            }
            "Page.frameStoppedLoading" if main(&params["frameId"]) => {
                tab.loading = false;
                tab.parsed = true;
                self.look_at_titles();
                // Chromium's history can be a step behind as the page shows.
                look = true;
            }
            "Page.domContentEventFired" => {
                tab.parsed = true;
                self.look_at_titles();
            }
            "Page.navigatedWithinDocument" if main(&params["frameId"]) => {
                tab.url = text(&params["url"]);
                // Going back within one document loads nothing.
                if std::mem::take(&mut tab.expected) {
                    tab.loading = false;
                    tab.parsed = true;
                }
                look = true;
            }
            "Page.frameNavigated" if params["frame"].get("parentId").is_none() => {
                let frame = &params["frame"];
                let failed = frame["unreachableUrl"].as_str();
                let url = text(&frame["url"]) + frame["urlFragment"].as_str().unwrap_or_default();
                tab.pages += 1;
                tab.crashed = false;
                // Nor does a page Chromium had kept.
                if params["type"] == "BackForwardCacheRestore" {
                    tab.expected = false;
                    tab.loading = false;
                    tab.parsed = true;
                }
                tab.refs.clear();
                tab.requests.clear();
                tab.held = None;
                tab.url = failed.map_or(url, str::to_owned);
                if failed.is_none() {
                    let shown = tab.url.clone();
                    self.check_shown(cdp, browser, &session, &shown);
                }
                browser.drop_idle_asks("");
                look = true;
            }
            "Page.javascriptDialogOpening" => {
                // A page that asks and waits would hang whoever drives it.
                let kind = text(&params["type"]);
                let leaving = kind == "beforeunload";
                let accepts = browser.accepts.clone();
                cdp.notify(
                    &session,
                    "Page.handleJavaScriptDialog",
                    json!({
                        "accept": leaving || accepts.is_some(),
                        "promptText": accepts.as_ref().map_or("", |yes| &yes.text),
                    }),
                );
                note = (!leaving).then(|| {
                    let said = cut(params["message"].as_str().unwrap_or_default(), 300);
                    let answer = match (accepts.is_some(), kind.as_str()) {
                        (true, _) => "It was accepted.",
                        (_, "confirm" | "prompt") => {
                            "It was dismissed. If it should be accepted, do the same again with `dialog`: accept."
                        }
                        _ => "It was dismissed.",
                    };
                    format!("The page showed a dialog ({kind}): \"{said}\". {answer}")
                });
            }
            "Page.fileChooserOpened" => {
                note = Some(
                    "The page asked for a file. The built-in browser cannot choose files.".into(),
                );
            }
            "Inspector.targetCrashed" => {
                tab.crashed = true;
                tab.loading = false;
                tab.held = None;
                browser.error = "This page crashed. Reload it to go on.".into();
                note = Some("The page crashed. Reload it to go on.".into());
            }
            "Runtime.consoleAPICalled" | "Runtime.exceptionThrown" | "Log.entryAdded" => {
                if let Some(entry) = super::page::console_entry(&method, &params) {
                    tab.console.push(entry);
                }
                return;
            }
            "Runtime.bindingCalled" if params["name"] == pick::TYPED => {
                browser
                    .typed
                    .hear(params["payload"].as_str().unwrap_or_default());
                return;
            }
            "Network.requestWillBeSent" => {
                super::page::request_sent(tab, &params);
                return;
            }
            "Network.responseReceived" => {
                super::page::response_received(tab, &params);
                return;
            }
            "Network.loadingFinished" | "Network.loadingFailed" => {
                super::page::request_ended(tab, &params);
                drop(world);
                return self.bump();
            }
            _ => return,
        }
        if let Some(note) = note {
            browser.note(note);
        }
        if look && let Some(tab) = browser.tab(&session) {
            tab.looks += 1;
            self.look_at_history(cdp, &key, &session, tab.looks);
        }
        self.tell(&mut world, &key);
        drop(world);
        self.bump();
    }

    /// The last guard: whatever way a page came to be shown, one whose Site
    /// was never let through is taken away again.
    fn check_shown(&self, cdp: &Cdp, browser: &mut Browser, session: &str, url: &str) {
        let Ok(parsed) = url::Url::parse(url) else {
            return;
        };
        // Chromium's own page for a load that failed.
        if parsed.scheme() == "chrome-error" {
            return;
        }
        let why = match sites::judge(&parsed, &self.own()) {
            Verdict::Open => return,
            Verdict::Ask(site) if browser.may_show(&site, self.remembered(&site)) => return,
            Verdict::Ask(site) => {
                format!("{site} opened without the user's answer, so it was closed.")
            }
            Verdict::Never(why) => why,
        };
        tracing::warn!("a page got past the site question and was closed");
        cdp.notify(session, "Page.navigate", json!({"url": "about:blank"}));
        browser.note(why);
    }

    fn look_at_history(self: &Arc<Self>, cdp: &Arc<Cdp>, key: &str, session: &str, asked: u64) {
        let (service, cdp) = (self.clone(), cdp.clone());
        let (key, session) = (key.to_owned(), session.to_owned());
        tokio::spawn(async move {
            let Ok(history) = cdp
                .call(&session, "Page.getNavigationHistory", json!({}))
                .await
            else {
                return;
            };
            let at = history["currentIndex"].as_u64().unwrap_or_default() as usize;
            let entries = history["entries"].as_array().map_or(0, Vec::len);
            let forward = at + 1 < entries;
            // A tab opened by a hub starts blank; that is not a page to go
            // back to.
            let back = (0..at).any(|index| !blank(&history["entries"][index]));
            if let Some(tab) = service
                .world()
                .browsers
                .get_mut(&key)
                .and_then(|browser| browser.tab(&session))
                .filter(|tab| tab.looks == asked)
            {
                (tab.back, tab.forward) = (back, forward);
            }
            service.changed(&key);
        });
    }

    /// Read the tabs' titles. Chromium reports a tab as it navigates, but not
    /// a page that names itself later.
    pub(super) async fn read_titles(&self) {
        let Ok(cdp) = self.cdp() else { return };
        let Ok(found) = cdp
            .call_within("", "Target.getTargets", json!({}), TICK)
            .await
        else {
            return;
        };
        let mut world = self.world();
        let mut changed = Vec::new();
        for info in found["targetInfos"].as_array().into_iter().flatten() {
            let title = info["title"].as_str().unwrap_or_default();
            // Chromium shows the address where there is no title.
            let url = info["url"].as_str().unwrap_or_default();
            let address = url.split_once("://").map_or(url, |(_, rest)| rest);
            let title = if title == address { "" } else { title };
            for (key, browser) in &mut world.browsers {
                let tab = browser
                    .tabs
                    .iter_mut()
                    .find(|tab| info["targetId"] == json!(tab.target));
                if let Some(tab) = tab.filter(|tab| tab.title != title) {
                    tab.title = title.to_owned();
                    changed.push(key.clone());
                }
            }
        }
        for key in &changed {
            self.tell(&mut world, key);
        }
        drop(world);
        if !changed.is_empty() {
            self.bump();
        }
    }
    fn look_at_titles(self: &Arc<Self>) {
        let service = self.clone();
        tokio::spawn(async move { service.read_titles().await });
    }

    fn download(&self, params: &Value) {
        let name = cut(
            params["suggestedFilename"].as_str().unwrap_or("a file"),
            100,
        );
        let frame = params["frameId"].as_str().unwrap_or_default();
        let key = {
            let mut world = self.world();
            // The frame may be one inside the page; then its tab is not known
            // by it, and the note is not worth a search.
            let found = world
                .browsers
                .iter_mut()
                .find(|(_, browser)| browser.tabs.iter().any(|tab| tab.target == frame));
            let Some((key, browser)) = found else { return };
            browser.note(format!(
                "The page started a download ({name}). The built-in browser refuses downloads."
            ));
            for tab in &mut browser.tabs {
                if tab.target == frame {
                    tab.loading = false;
                }
            }
            key.clone()
        };
        self.changed(&key);
    }

    /// A request waits for the hub's word.
    fn paused(self: &Arc<Self>, cdp: &Arc<Cdp>, session: &str, params: &Value) {
        let request = params["requestId"].as_str().unwrap_or_default();
        let url = params["request"]["url"].as_str().unwrap_or_default();
        let go = || {
            cdp.notify(
                session,
                "Fetch.continueRequest",
                json!({"requestId": request}),
            )
        };
        let mut world = self.world();
        let Some((key, browser)) = world.owner(session) else {
            return stop(cdp, session, request);
        };
        let top = params["resourceType"] == "Document"
            && browser
                .tab(session)
                .is_some_and(|tab| params["frameId"] == json!(tab.target));
        if !top {
            // Scripts, images and frames load as in any browser, but for what
            // is never loaded.
            let own = self.own();
            return if sites::never(url, &own) {
                stop(cdp, session, request)
            } else {
                go()
            };
        }
        let verdict = match url::Url::parse(url) {
            Ok(url) => sites::judge(&url, &self.own()),
            Err(_) => Verdict::Never("That address cannot be read.".into()),
        };
        let key = key.clone();
        let load = params["networkId"].as_str().unwrap_or_default();
        let remembered = |site: &str| self.remembered(site);
        match browser.admit(session, url, load, verdict, remembered, Instant::now()) {
            Admission::Go => go(),
            Admission::Stop(why) => {
                if let Some(tab) = browser.tab(session) {
                    tab.blocked = Some(why);
                }
                stop(cdp, session, request);
            }
            Admission::Hold(ask) => {
                if let Some(tab) = browser.tab(session) {
                    tab.loading = true;
                    tab.held = Some(Held {
                        request: request.to_owned(),
                        ask: ask.id,
                        site: ask.site,
                    });
                }
            }
        }
        self.tell(&mut world, &key);
        drop(world);
        self.bump();
    }

    /// The user's answer to a question.
    pub(super) fn decide(&self, key: &str, id: &str, allow: bool, remember: bool) -> Result<()> {
        let cdp = self.cdp()?;
        let site = {
            let world = self.world();
            let ask = world
                .browsers
                .get(key)
                .and_then(|browser| browser.asks.iter().find(|ask| ask.id == id));
            ask.map(|ask| ask.site.clone())
                .ok_or_else(|| anyhow!("That question is no longer open."))?
        };
        if remember {
            crate::services::platform::blocking(|| self.sites.set(&site, Some(allow)))
                .context("The answer could not be saved")?;
        }
        {
            let mut world = self.world();
            let Some(browser) = world.browsers.get_mut(key) else {
                return Ok(());
            };
            if allow {
                browser.allow(&site);
            } else {
                browser.refuse(&site);
            }
            for tab in &mut browser.tabs {
                let Some(held) = tab.held.take_if(|held| held.site == site) else {
                    continue;
                };
                if allow {
                    cdp.notify(
                        &tab.session,
                        "Fetch.continueRequest",
                        json!({"requestId": held.request}),
                    );
                } else {
                    tab.blocked = Some(refusal(&site));
                    stop(&cdp, &tab.session, &held.request);
                }
            }
            browser.drop_idle_asks("");
        }
        self.changed(key);
        Ok(())
    }

    /// Ask about `site` again, everywhere.
    pub(super) fn forget_site(&self, site: &str) -> Result<()> {
        crate::services::platform::blocking(|| self.sites.set(site, None))
            .context("The change could not be saved")?;
        for browser in self.world().browsers.values_mut() {
            browser.allowed.remove(site);
            browser.refused.remove(site);
        }
        Ok(())
    }

    // ---- Time passing ----

    /// Leases, runs, drivers and Sessions that ended.
    fn sweep(self: &Arc<Self>, now: Instant) {
        let keys: Vec<String> = self.world().browsers.keys().cloned().collect();
        if self.allows_all() {
            // Questions from before the user switched them off.
            for key in &keys {
                let asks = match self.world().browsers.get(key) {
                    Some(browser) => browser.asks.clone(),
                    None => continue,
                };
                for ask in asks {
                    let _ = self.decide(key, &ask.id, true, false);
                }
            }
        }
        for key in keys {
            let listed = self.listed(&key);
            let end = {
                let mut world = self.world();
                let Some(browser) = world.browsers.get_mut(&key) else {
                    continue;
                };
                browser.leases.retain(|_, until| *until > now);
                if browser.watched() || browser.turn.try_lock().is_err() {
                    browser.used = Some(now);
                }
                if browser
                    .agent_at
                    .is_some_and(|at| now.saturating_duration_since(at) >= RUN_ENDS)
                    && let Some(recorder) = browser.recorder.take()
                {
                    recorder.finish();
                }
                // The user deleted it, or switched recording off.
                if browser.recorder.as_ref().is_some_and(|run| run.ended()) {
                    browser.recorder = None;
                }
                if listed == Listed::Running {
                    browser.listed = true;
                    browser.missing = 0;
                } else if key != YOU && browser.listed {
                    browser.missing += 1;
                }
                let idle = browser.used.is_none_or(|at| {
                    now.saturating_duration_since(at) >= self.host.tuning.idle_exit
                });
                let ended = TICK * browser.missing > self.host.tuning.ended;
                if !browser.is_open() && (ended || !browser.watched()) {
                    // A call may be opening it right now.
                    if ended || idle {
                        world.browsers.remove(&key);
                        self.host.asks.set(&key, None);
                    }
                    continue;
                }
                // A caller the hub lists no Session for has no end to see.
                browser.is_open() && (ended || (key != YOU && !browser.listed && idle))
            };
            if end {
                let service = self.clone();
                tokio::spawn(async move { service.end(&key).await });
                continue;
            }
            // Chromium can lose the request for frames as a page changes
            // process.
            self.recast(&key);
            self.cast(&key);
            self.at_rest(&key, now);
            self.changed(&key);
        }
        let mut world = self.world();
        if world.browsers.values().any(Browser::watched) {
            self.look_at_titles();
        }
        if world.browsers.values().any(Browser::is_open) {
            world.open_at = Some(now);
        }
        // Not while one is being made.
        if world
            .open_at
            .is_some_and(|at| now.saturating_duration_since(at) >= self.host.tuning.idle_exit)
            && let Ok(_starting) = self.starting.try_lock()
            && let Some(running) = world.running.take()
        {
            drop(world);
            tokio::task::spawn_blocking(move || drop(running));
        }
    }
}

/// Whether a frame has the pixels asked for, give or take rounding.
fn fits(data: &str, viewport: Viewport) -> bool {
    let near = |got: u32, css: u32| (f64::from(got) - f64::from(css) * viewport.scale).abs() <= 2.0;
    // One that cannot be read is shown as it is.
    jpeg_size(data)
        .is_none_or(|(width, height)| near(width, viewport.width) && near(height, viewport.height))
}

/// A JPEG's size, from the start of its base64.
fn jpeg_size(data: &str) -> Option<(u32, u32)> {
    let start = data.get(..data.len().min(4096) / 4 * 4)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(start)
        .ok()?;
    let number = |at: usize| {
        let pair = bytes.get(at..at + 2)?;
        Some(u32::from(u16::from_be_bytes([pair[0], pair[1]])))
    };
    let mut at = 2;
    loop {
        // The frame header says the size; the parts before it, their length.
        if matches!(bytes.get(at + 1)?, 0xc0..=0xc2) {
            return Some((number(at + 7)?, number(at + 5)?));
        }
        at += 2 + number(at + 2)? as usize;
    }
}

/// Fail a paused request.
fn stop(cdp: &Cdp, session: &str, request: &str) {
    cdp.notify(
        session,
        "Fetch.failRequest",
        json!({"requestId": request, "errorReason": "BlockedByClient"}),
    );
}

fn blank(entry: &Value) -> bool {
    entry["url"] == "about:blank"
}

pub(super) fn cut(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

fn frame_event(key: &str, browser: &mut Browser) -> Option<Event> {
    let frame = browser.frame.as_mut()?;
    browser.seq += 1;
    frame["seq"] = json!(browser.seq);
    Some(Event::new(
        format!("{}{key}", events::BROWSER_FRAME_PREFIX),
        "hub",
        frame.clone(),
    ))
}

/// Lay the page out to `viewport`, in a window that suits it.
async fn lay_out(cdp: &Cdp, target: &str, session: &str, viewport: Viewport) -> Result<()> {
    place_window(cdp, target, viewport).await;
    cdp.call(
        session,
        "Emulation.setDeviceMetricsOverride",
        metrics(viewport),
    )
    .await?;
    Ok(())
}

fn metrics(viewport: Viewport) -> Value {
    json!({
        "width": viewport.width,
        "height": viewport.height,
        "screenWidth": viewport.width,
        "screenHeight": viewport.height,
        "deviceScaleFactor": viewport.scale,
        "mobile": false,
    })
}

/// Put the tab's window on the screen whose pixels are as dense as the
/// viewport's, which decides how sharp its frames are.
async fn place_window(cdp: &Cdp, target: &str, viewport: Viewport) {
    let Viewport {
        width,
        height,
        scale,
    } = viewport;
    let (_, left) = chromium::SCREENS
        .into_iter()
        .find(|(density, _)| *density >= scale)
        .unwrap_or(chromium::SCREENS[chromium::SCREENS.len() - 1]);
    // An older Chromium has one screen: its frames are less sharp, no more.
    if let Ok(window) = cdp
        .call(
            "",
            "Browser.getWindowForTarget",
            json!({"targetId": target}),
        )
        .await
    {
        let _ = cdp
            .call(
                "",
                "Browser.setWindowBounds",
                json!({"windowId": window["windowId"], "bounds": {
                    "left": left, "top": 0, "width": width, "height": height + 100}}),
            )
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_of_another_size_is_known_by_its_header() {
        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe0, 0, 4, 1, 2];
        jpeg.extend([0xff, 0xc0, 0, 17, 8, 2, 88, 3, 232, 3]);
        let data = base64::engine::general_purpose::STANDARD.encode(&jpeg);
        assert_eq!(jpeg_size(&data), Some((1000, 600)));
        let view = |width, height, scale| Viewport {
            width,
            height,
            scale,
        };
        assert!(fits(&data, view(1000, 600, 1.0)) && fits(&data, view(800, 480, 1.25)));
        assert!(!fits(&data, view(1000, 600, 2.0)));
        assert!(jpeg_size("").is_none() && jpeg_size("AAAA").is_none());
    }
}
