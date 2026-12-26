//! What an agent does in its Session's Browser: open, look, act.
use super::{
    cdp::{self, Refused},
    keys,
    page::{Element, Page, REQUEST, failures},
    service::{Browsers, cut},
    sites::{self, Verdict},
    world::{Accept, Shown, Viewport, YOU, now_ms, refusal},
};
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// How long a page may take to be read, and then to finish loading.
const READ: Duration = Duration::from_secs(30);
const FINISHED: Duration = Duration::from_secs(8);
/// How long an action waits for the requests it caused.
const ANSWERED: Duration = Duration::from_secs(2);
const LONGEST_WAIT: u64 = 30_000;
const VALUE_LIMIT: usize = 64 * 1024;
const LOG_LIMIT: usize = 64 * 1024;

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Open {
    pub url: Option<String>,
    pub go: Option<String>,
    pub tab: Option<String>,
    pub new_tab: bool,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Act {
    pub action: String,
    #[serde(rename = "ref")]
    pub element: Option<String>,
    pub text: Option<String>,
    pub key: Option<String>,
    pub value: Option<String>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub ms: Option<u64>,
    pub submit: bool,
    pub clear: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub dialog: Option<String>,
}

/// `e12`, as a snapshot writes it.
fn node(text: &str) -> Result<u64> {
    let name = text.trim().trim_start_matches('[').trim_end_matches(']');
    let name = name.strip_prefix("ref=").unwrap_or(name);
    name.strip_prefix('e')
        .and_then(|digits| digits.parse().ok())
        .ok_or_else(|| anyhow!("`ref` is written like e12. Take a snapshot and use a ref from it."))
}

/// A size a page can be laid out to.
pub(super) fn sized(width: u32, height: u32, scale: f64) -> Viewport {
    Viewport {
        width: width.clamp(100, 4096),
        height: height.clamp(100, 4096),
        scale: if scale.is_finite() {
            scale.clamp(1.0, 3.0)
        } else {
            1.0
        },
    }
}

/// Chromium's reason a page did not load, for the one who asked for it.
fn load_failure(url: &str, reason: &str) -> String {
    let url = sites::shown(url);
    match reason.trim_start_matches("net::") {
        "ERR_CONNECTION_REFUSED" => {
            format!("Nothing answers at {url}. Is its server running, and on that port?")
        }
        "ERR_NAME_NOT_RESOLVED" | "ERR_ADDRESS_UNREACHABLE" => {
            format!("{url} could not be found. Check the address.")
        }
        "ERR_CONNECTION_TIMED_OUT" | "ERR_TIMED_OUT" => {
            format!("{url} did not answer in time. Check that it is running, then try again.")
        }
        "ERR_CONNECTION_RESET" | "ERR_EMPTY_RESPONSE" | "ERR_CONNECTION_CLOSED" => {
            format!("The server at {url} closed the connection without a page. Look at its log.")
        }
        "ERR_SSL_PROTOCOL_ERROR" => {
            format!("{url} does not speak https. Try the same address with http://.")
        }
        reason if reason.starts_with("ERR_CERT") => format!(
            "The certificate of {url} is not trusted ({reason}). Use http://, or a certificate this machine trusts."
        ),
        reason => format!("{url} did not load ({reason})."),
    }
}

/// How a wait for a page ended.
pub(super) enum Loaded {
    Yes,
    /// Shown, but not finished.
    Partly,
    /// The user has not answered about this Site.
    Unanswered(String),
}

impl Browsers {
    /// The active tab, to talk to.
    pub(super) fn page(&self, key: &str) -> Result<Page> {
        let mut world = self.world();
        if let Some(browser) = world.browsers.get_mut(key) {
            browser.used = Some(Instant::now());
        }
        let tab = world
            .browsers
            .get(key)
            .and_then(|browser| browser.active())
            .filter(|tab| tab.ready)
            .ok_or_else(|| {
                anyhow!("No page is open. Open one first, such as http://localhost:3000.")
            })?;
        if tab.crashed {
            bail!("This page crashed. Reload it (`go`: \"reload\") or open another.");
        }
        let running = world.running.as_ref().ok_or(cdp::Gone)?;
        Ok(Page {
            cdp: running.cdp.clone(),
            session: tab.session.clone(),
        })
    }

    /// `Page`, after an action.
    async fn answer(&self, key: &str) -> Value {
        self.read_titles().await;
        match self.world().browsers.get_mut(key) {
            Some(browser) => browser.page(),
            None => Value::Null,
        }
    }

    fn turn(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut world = self.world();
        let browser = world.browsers.entry(key.to_owned()).or_default();
        browser.used = Some(Instant::now());
        browser.turn.clone()
    }

    /// The agent acts: the pane shows it, and its run is recorded.
    fn step(&self, key: &str, kind: &str, label: String, position: Option<(f64, f64)>) {
        self.step_on(key, kind, label, position, None);
    }

    /// `step`, on the page the agent is going to (`url`) rather than the
    /// active one.
    fn step_on(
        &self,
        key: &str,
        kind: &str,
        label: String,
        position: Option<(f64, f64)>,
        url: Option<String>,
    ) {
        let now = Instant::now();
        // Read before the lock: it is what the recording is called.
        let title = self.session_title(key);
        {
            let mut world = self.world();
            let Some(browser) = world.browsers.get_mut(key) else {
                return;
            };
            browser.agent_acts(now);
            browser.step = Some(Shown {
                kind: kind.to_owned(),
                label: label.clone(),
                position,
                at: now_ms(),
            });
            let url = url
                .or_else(|| browser.active().map(|tab| tab.shown_url()))
                .unwrap_or_default();
            if browser.recorder.as_ref().is_none_or(|run| run.ended())
                && browser.is_open()
                && key != YOU
            {
                browser.recorder = self
                    .recordings()
                    .and_then(|store| store.begin(key, &title, &url));
            }
            if let Some(recorder) = browser.recording() {
                recorder.step(super::recordings::Step {
                    kind: kind.to_owned(),
                    label,
                    url,
                    at: position,
                });
            }
        }
        self.cast(key);
        self.changed(key);
    }

    fn session_title(&self, key: &str) -> String {
        let rows = self
            .host
            .rows
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rows.get(key)
            .and_then(|row| {
                ["label", "customName", "name", "title"]
                    .iter()
                    .find_map(|field| row[*field].as_str().filter(|text| !text.is_empty()))
            })
            .unwrap_or_default()
            .to_owned()
    }

    /// Wait for the active tab to show what it was sent to. Time in which the
    /// user is being asked is counted apart.
    async fn loaded(&self, key: &str, tab: &str) -> Result<Loaded> {
        const LOOK: Duration = Duration::from_millis(250);
        let (mut asked, mut reading, mut finishing) =
            (Duration::ZERO, Duration::ZERO, Duration::ZERO);
        loop {
            let look = |world: &mut super::world::World| {
                let Some(browser) = world.browsers.get(key).filter(|b| b.is_open()) else {
                    return Some(Err(anyhow!(
                        "The browser was closed. Open the page again to go on."
                    )));
                };
                let Some(tab) = browser.tabs.iter().find(|row| row.id == tab) else {
                    return Some(Err(anyhow!("The tab was closed.")));
                };
                (!tab.loading && tab.held.is_none() || tab.crashed).then_some(Ok(()))
            };
            let from = Instant::now();
            if let Some(done) = self.until(LOOK, look).await {
                return done.map(|()| Loaded::Yes);
            }
            let passed = from.elapsed();
            let (held, parsed) = {
                let world = self.world();
                let found = world
                    .browsers
                    .get(key)
                    .and_then(|browser| browser.tabs.iter().find(|row| row.id == tab));
                match found {
                    Some(tab) => (tab.held.as_ref().map(|held| held.site.clone()), tab.parsed),
                    None => continue,
                }
            };
            if let Some(site) = held {
                asked += passed;
                if asked >= self.host.tuning.ask_wait {
                    return Ok(Loaded::Unanswered(site));
                }
            } else if parsed {
                finishing += passed;
                if finishing >= FINISHED {
                    return Ok(Loaded::Partly);
                }
            } else {
                reading += passed;
                if reading >= READ {
                    return Ok(Loaded::Partly);
                }
            }
        }
    }

    /// Before looking at a page or acting on it: let one that is on its way
    /// arrive, but do not wait on the user or a slow server.
    async fn ready(&self, key: &str) {
        let _ = self
            .until(Duration::from_secs(5), |world| {
                world
                    .browsers
                    .get(key)
                    .and_then(|browser| browser.active())
                    .is_none_or(|tab| tab.parsed || !tab.loading || tab.held.is_some())
                    .then_some(())
            })
            .await;
    }

    pub(super) async fn open(self: &Arc<Self>, key: &str, params: Open) -> Result<Value> {
        let turn = self.turn(key);
        let _turn = turn.lock().await;
        match (&params.url, &params.go, &params.tab) {
            (Some(url), None, None) => {
                let url = sites::parse(url)?;
                match sites::judge(&url, &self.own()) {
                    Verdict::Never(why) => bail!(why),
                    // Said at once, without starting a load to stop it.
                    Verdict::Ask(site) if self.refused(key, &site) => bail!(refusal(&site)),
                    _ => {}
                }
                self.open_browser(key).await?;
                if params.new_tab {
                    self.new_tab(key).await?;
                }
                let shown = sites::shown(url.as_str());
                let label = format!("Open {}", cut(&shown, 200));
                self.step_on(key, "open", label, None, Some(shown));
                self.go_to(key, Go::To(url.to_string())).await?;
            }
            (None, Some(go), None) => {
                let (go, label) = match go.as_str() {
                    "back" => (Go::Back, "Go back"),
                    "forward" => (Go::Forward, "Go forward"),
                    "reload" => (Go::Reload, "Reload"),
                    _ => bail!("`go` is back, forward or reload."),
                };
                self.any_page(key)?;
                self.step(key, "open", label.into(), None);
                self.go_to(key, go).await?;
            }
            (None, None, Some(tab)) => {
                self.any_page(key)?;
                self.show_tab(key, tab)?;
                self.step(key, "open", format!("Switch to tab {tab}"), None);
            }
            (None, None, None) if params.new_tab => {
                bail!("Give `url` as well: the address to open in the new tab.")
            }
            _ => bail!("Give one of `url`, `go` or `tab`."),
        }
        Ok(self.answer(key).await)
    }

    /// There is a page to go back from or reload, even a crashed one.
    fn any_page(&self, key: &str) -> Result<()> {
        match self.world().browsers.get(key) {
            Some(browser) if browser.active().is_some() => Ok(()),
            _ => bail!("No page is open. Open one first, such as http://localhost:3000."),
        }
    }

    fn refused(&self, key: &str, site: &str) -> bool {
        let world = self.world();
        let browser = world.browsers.get(key);
        browser.is_some_and(|browser| browser.refused.contains(site))
            || (self.sites.answer(site) == Some(false)
                && browser.is_none_or(|browser| !browser.allowed.contains(site)))
    }

    async fn go_to(self: &Arc<Self>, key: &str, go: Go) -> Result<()> {
        let tab = self.leave(key)?;
        let load = self.load(key, go);
        tokio::pin!(load);
        // Chromium answers when the page is shown or has failed; until then
        // the user may be asked. Both are watched, and the answer is final.
        let failed = tokio::select! {
            failed = &mut load => failed?,
            waited = self.unanswered(key, &tab) => bail!(unanswered(&waited)),
        };
        if let Some(why) = self.take_blocked(key, &tab) {
            bail!(why);
        }
        if let Some(failure) = failed {
            bail!(failure);
        }
        match self.loaded(key, &tab).await? {
            Loaded::Yes | Loaded::Partly => {}
            Loaded::Unanswered(site) => bail!(unanswered(&site)),
        }
        match self.take_blocked(key, &tab) {
            Some(why) => Err(anyhow!(why)),
            None => Ok(()),
        }
    }

    /// Resolves when the user has been asked for as long as an agent waits.
    async fn unanswered(&self, key: &str, tab: &str) -> String {
        loop {
            let site = self.until(Duration::from_secs(3600), |world| {
                let browser = world.browsers.get(key)?;
                let tab = browser.tabs.iter().find(|row| row.id == tab)?;
                tab.held.as_ref().map(|held| held.site.clone())
            });
            let Some(site) = site.await else { continue };
            let answered = self
                .until(self.host.tuning.ask_wait, |world| {
                    let browser = world.browsers.get(key)?;
                    browser
                        .tabs
                        .iter()
                        .find(|row| row.id == tab)
                        .is_none_or(|tab| tab.held.is_none())
                        .then_some(())
                })
                .await;
            if answered.is_none() {
                return site;
            }
        }
    }

    fn take_blocked(&self, key: &str, tab: &str) -> Option<String> {
        let mut world = self.world();
        let browser = world.browsers.get_mut(key)?;
        let tab = browser.tabs.iter_mut().find(|row| row.id == tab)?;
        tab.blocked.take()
    }

    /// The active tab is about to go elsewhere. Answers its id.
    pub(super) fn leave(&self, key: &str) -> Result<String> {
        let mut world = self.world();
        let browser = world.browsers.get_mut(key).ok_or(cdp::Gone)?;
        browser.error.clear();
        let tab = browser.active_mut().ok_or(cdp::Gone)?;
        tab.blocked = None;
        Ok(tab.id.clone())
    }

    /// Send the active tab somewhere. Answers why it could not, when Chromium
    /// says so; an error is one of the browser itself.
    pub(super) async fn load(&self, key: &str, go: Go) -> Result<Option<String>> {
        let cdp = self.cdp()?;
        let (session, crashed) = {
            let world = self.world();
            let tab = world.browsers.get(key).and_then(|browser| browser.active());
            tab.map(|tab| (tab.session.clone(), tab.crashed))
                .ok_or(cdp::Gone)?
        };
        let page = Page { cdp, session };
        // A script that never ends would keep its page here: the next one of
        // the same Site needs its process. Nobody misses it in a page that is
        // being left.
        if !crashed && page.evaluate("0", Duration::from_secs(1)).await.is_err() {
            page.cdp
                .notify(&page.session, "Runtime.terminateExecution", json!({}));
        }
        match go {
            Go::To(url) => {
                // Answered when the page is shown, which may wait for the
                // user, so the limit is theirs and the page's together.
                let limit = self.host.tuning.ask_wait + READ + FINISHED;
                let answer = page
                    .cdp
                    .call_within(&page.session, "Page.navigate", json!({"url": url}), limit)
                    .await;
                let answer = match answer {
                    Ok(answer) => answer,
                    Err(error) if error.is::<Refused>() => {
                        return Ok(Some(load_failure(&url, &error.to_string())));
                    }
                    Err(error) => return Err(error),
                };
                let reason = answer["errorText"].as_str().unwrap_or_default();
                if reason == "net::ERR_ABORTED" || answer["isDownload"] == true {
                    // Another load took its place, there is no page (204), or
                    // it is a download, which Chromium says a moment later.
                    self.until(Duration::from_millis(300), |world| {
                        let browser = world.browsers.get(key)?;
                        (!browser.notes.is_empty()).then_some(())
                    })
                    .await;
                    return Ok(None);
                }
                Ok((!reason.is_empty()).then(|| load_failure(&url, reason)))
            }
            Go::Reload => {
                self.begin(key, &page.session);
                page.call("Page.reload", json!({})).await?;
                Ok(None)
            }
            Go::Back | Go::Forward => {
                let history = page.call("Page.getNavigationHistory", json!({})).await?;
                let at = history["currentIndex"].as_u64().unwrap_or_default() as usize;
                let next = match go {
                    Go::Back => at.checked_sub(1),
                    _ => Some(at + 1),
                };
                let entry = next
                    .map(|index| &history["entries"][index])
                    .filter(|entry| {
                        entry["id"].is_number() && (go != Go::Back || entry["url"] != "about:blank")
                    });
                let Some(entry) = entry else {
                    return Ok(Some(
                        match go {
                            Go::Back => "There is no page to go back to.",
                            _ => "There is no page to go forward to.",
                        }
                        .into(),
                    ));
                };
                self.begin(key, &page.session);
                page.call(
                    "Page.navigateToHistoryEntry",
                    json!({"entryId": entry["id"]}),
                )
                .await?;
                Ok(None)
            }
        }
    }

    /// These calls answer before the page has begun to load. It counts as
    /// loading from here on, until it stops or shows a page.
    fn begin(&self, key: &str, session: &str) {
        if let Some(tab) = self
            .world()
            .browsers
            .get_mut(key)
            .and_then(|browser| browser.tab(session))
        {
            tab.loading = true;
            tab.expected = true;
            tab.parsed = false;
        }
    }

    pub(super) async fn snapshot(&self, key: &str) -> Result<Value> {
        self.ready(key).await;
        let page = self.page(key)?;
        let (url, pages) = self.shown(key, &page.session)?;
        let snapshot = page.snapshot(&url).await?;
        if let Some(tab) = self
            .world()
            .browsers
            .get_mut(key)
            .and_then(|browser| browser.tab(&page.session))
            // Of a page that has gone meanwhile, no ref is any use.
            .filter(|tab| tab.pages == pages)
        {
            tab.refs.extend(snapshot.refs);
        }
        let mut answer = self.answer(key).await;
        answer["tree"] = json!(snapshot.text);
        Ok(answer)
    }

    /// `node`, or the element that took its place: many pages draw their
    /// parts anew all the time, faster than an agent can look and act. Only
    /// where there is no doubt, which is one element of its role and name
    /// then and one now.
    async fn current(&self, key: &str, page: &Page, node: u64) -> Result<u64> {
        if page.has(node).await {
            return Ok(node);
        }
        let (url, pages) = self.shown(key, &page.session)?;
        let refs = page.snapshot(&url).await?.refs;
        let mut world = self.world();
        let tab = world
            .browsers
            .get_mut(key)
            .and_then(|browser| browser.tab(&page.session))
            .filter(|tab| tab.pages == pages);
        let Some(tab) = tab else { return Ok(node) };
        let Some(called @ Some(_)) = tab.refs.get(&node) else {
            return Ok(node);
        };
        let now = refs.iter().find(|(_, other)| *other == called);
        let now = now.map_or(node, |(now, _)| *now);
        tab.refs.extend(refs);
        Ok(now)
    }

    fn shown(&self, key: &str, session: &str) -> Result<(String, u64)> {
        let mut world = self.world();
        let tab = world
            .browsers
            .get_mut(key)
            .and_then(|browser| browser.tab(session))
            .ok_or(cdp::Gone)?;
        Ok((tab.url.clone(), tab.pages))
    }

    /// The element a ref names, on the page that is open now. Ids are counted
    /// from the start again on another page, where one may be a different
    /// element.
    fn named(&self, key: &str, session: &str, text: &str) -> Result<u64> {
        let node = node(text)?;
        let mut world = self.world();
        let known = world
            .browsers
            .get_mut(key)
            .and_then(|browser| browser.tab(session))
            .is_some_and(|tab| tab.refs.contains_key(&node));
        if known {
            Ok(node)
        } else {
            bail!(
                "e{node} is not from a snapshot of this page. Take a new snapshot and use a ref from it."
            )
        }
    }

    pub(super) async fn act(self: &Arc<Self>, key: &str, params: Act) -> Result<Value> {
        let turn = self.turn(key);
        let _turn = turn.lock().await;
        let accepts = match params.dialog.as_deref().unwrap_or_default() {
            "" | "dismiss" => None,
            "accept" => Some(Accept {
                text: params.value.clone().unwrap_or_default(),
            }),
            _ => bail!("`dialog` is accept or dismiss."),
        };
        let _accepting = self.accepting(key, accepts);
        self.ready(key).await;
        let page = self.page(key)?;
        let (from, began) = (Instant::now(), now_ms());
        let action = params.action.as_str();
        let named = params
            .element
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .map(|text| self.named(key, &page.session, text))
            .transpose()?;
        let named = match named {
            Some(node) => Some(self.current(key, &page, node).await?),
            None => None,
        };
        let wanted = || {
            named.ok_or_else(|| {
                anyhow!("`{action}` needs `ref`, the element's ref in the latest snapshot.")
            })
        };
        match action {
            "click" | "doubleClick" | "hover" => {
                let at = match (named, params.x, params.y) {
                    (Some(node), ..) => {
                        let element = page.describe(node).await?;
                        if element.disabled && action != "hover" {
                            bail!(
                                "e{node} ({}) is disabled, so a click does nothing. Do first what enables it.",
                                element.called()
                            );
                        }
                        let at = page.point(node).await?;
                        let verb = match action {
                            "click" => "Click",
                            "doubleClick" => "Double-click",
                            _ => "Point at",
                        };
                        let label = format!("{verb} {}", element.called());
                        self.step(key, action, label, Some(at));
                        at
                    }
                    (None, Some(x), Some(y)) if x.is_finite() && y.is_finite() => {
                        self.step(
                            key,
                            action,
                            format!("Click at {x:.0}, {y:.0}"),
                            Some((x, y)),
                        );
                        (x, y)
                    }
                    _ => return wanted().map(|_| Value::Null),
                };
                let presses = match action {
                    "click" => 1,
                    "doubleClick" => 2,
                    _ => 0,
                };
                page.mouse(at, presses).await?;
            }
            "type" => {
                let node = wanted()?;
                let Some(text) = &params.text else {
                    bail!("`type` needs `text`, what to write.");
                };
                let element = page.describe(node).await?;
                if element.disabled {
                    bail!(
                        "e{node} ({}) is disabled, so nothing can be written there.",
                        element.called()
                    );
                }
                if !element.editable {
                    bail!(
                        "e{node} is {} and takes no text. Use the ref of a text field; `click` checks a box and `select` chooses from a list.",
                        element.tag
                    );
                }
                let at = page.place(node).await?;
                self.step(key, action, typing(&element, text), Some(at));
                page.write(node, &element, text, params.clear).await?;
                if params.submit {
                    page.press(&keys::parse("Enter")?).await?;
                }
            }
            "press" => {
                let press = keys::parse(params.key.as_deref().unwrap_or_default())?;
                if let Some(node) = named {
                    page.call("DOM.focus", json!({"backendNodeId": node}))
                        .await
                        .map_err(|_| anyhow!("e{node} cannot have the keyboard. Click it, or press the key without `ref`."))?;
                }
                // One character pressed in a password field is a part of it.
                let secret = !press.text.is_empty()
                    && page.focused().await.map_or(true, |element| element.secret);
                let label = if secret {
                    "Press a key".into()
                } else {
                    format!("Press {}", params.key.as_deref().unwrap_or_default().trim())
                };
                self.step(key, action, cut(&label, 60), None);
                page.press(&press).await?;
            }
            "select" => {
                let node = wanted()?;
                let Some(value) = params.value.as_deref().or(params.text.as_deref()) else {
                    bail!("`select` needs `value`, the choice to make.");
                };
                let element = page.describe(node).await?;
                if element.disabled {
                    bail!("e{node} ({}) is disabled.", element.called());
                }
                let at = page.place(node).await?;
                let chosen = page.choose(node, value).await?;
                let label = format!("Choose \"{chosen}\" in {}", element.called());
                self.step(key, action, label, Some(at));
            }
            "scroll" => match (named, params.y) {
                (Some(node), None) => {
                    let at = page.place(node).await?;
                    self.step(key, action, "Scroll to an element".into(), Some(at));
                }
                (named, Some(y)) if y.is_finite() => {
                    let at = match named {
                        Some(node) => page.place(node).await?,
                        None => {
                            let world = self.world();
                            let view = world
                                .browsers
                                .get(key)
                                .map(|browser| browser.viewport)
                                .unwrap_or_default();
                            (f64::from(view.width) / 2.0, f64::from(view.height) / 2.0)
                        }
                    };
                    let way = if y < 0.0 { "up" } else { "down" };
                    self.step(key, action, format!("Scroll {way}"), Some(at));
                    page.wheel(at, y).await?;
                }
                _ => bail!(
                    "`scroll` needs `ref`, an element to bring into view, or `y`, how many pixels to go down."
                ),
            },
            "wait" => {
                let limit =
                    Duration::from_millis(params.ms.unwrap_or(LONGEST_WAIT).min(LONGEST_WAIT));
                match params
                    .text
                    .as_deref()
                    .filter(|text| !text.trim().is_empty())
                {
                    Some(text) => {
                        self.step(key, action, format!("Wait for \"{}\"", cut(text, 60)), None);
                        self.wait_for(key, text, limit).await?;
                    }
                    None if params.ms.is_some() => {
                        self.step(key, action, "Wait".into(), None);
                        tokio::time::sleep(limit).await;
                    }
                    None => {
                        bail!("`wait` needs `text`, what should appear, or `ms`, how long to wait.")
                    }
                }
            }
            "resize" => {
                let (Some(width), Some(height)) = (params.width, params.height) else {
                    bail!("`resize` needs `width` and `height` in pixels.");
                };
                let wanted = self.resize(key, width, height);
                self.step(
                    key,
                    action,
                    format!("Resize to {} x {}", wanted.width, wanted.height),
                    None,
                );
                self.fit(key);
                self.until(cdp::CALL, |world| {
                    let tab = world.browsers.get(key)?.active()?;
                    (tab.viewport == Some(wanted)).then_some(())
                })
                .await;
            }
            "" => bail!(
                "Give `action`: click, doubleClick, hover, type, press, select, scroll, wait or resize."
            ),
            other => bail!(
                "There is no action `{}`. Use click, doubleClick, hover, type, press, select, scroll, wait or resize.",
                cut(other, 40)
            ),
        }
        self.settle(key, from).await?;
        if let Some(browser) = self.world().browsers.get_mut(key)
            && let Some(failed) = browser.active().and_then(|tab| failures(tab, began))
        {
            browser.note(failed);
        }
        Ok(self.answer(key).await)
    }

    /// Answer the page's dialogs with `accepts` until the guard is dropped,
    /// even when the action is given up half-way.
    fn accepting<'a>(&'a self, key: &'a str, accepts: Option<Accept>) -> impl Drop + 'a {
        struct Until<'a>(&'a Browsers, &'a str);
        impl Drop for Until<'_> {
            fn drop(&mut self) {
                if let Some(browser) = self.0.world().browsers.get_mut(self.1) {
                    browser.accepts = None;
                }
            }
        }
        if let Some(browser) = self.world().browsers.get_mut(key) {
            browser.accepts = accepts;
        }
        Until(self, key)
    }

    fn resize(&self, key: &str, width: u32, height: u32) -> Viewport {
        let mut world = self.world();
        let Some(browser) = world.browsers.get_mut(key) else {
            return Viewport::default();
        };
        browser.viewport = sized(width, height, browser.viewport.scale);
        browser.viewport
    }

    async fn wait_for(&self, key: &str, text: &str, limit: Duration) -> Result<()> {
        let deadline = Instant::now() + limit;
        loop {
            // The text may come on another page, or in another tab.
            if let Ok(page) = self.page(key)
                && page.shows(text).await?
            {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!(
                    "\"{}\" did not appear in {} seconds. Take a snapshot to see what is on the page.",
                    cut(text, 60),
                    limit.as_secs_f64()
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// After an action: let the page react, and wait for the page or the
    /// data it went for. A page that does nothing costs a few milliseconds.
    async fn settle(&self, key: &str, from: Instant) -> Result<()> {
        let mut waited_for_data = Duration::ZERO;
        for _ in 0..4 {
            // The page may have opened a new tab, which is not ready yet.
            self.ready_tab(key).await;
            let Ok(page) = self.page(key) else {
                return Ok(());
            };
            // Two pictures: one with what its handlers did, one with what
            // they left to do, such as a scroll.
            let _ = page
                .evaluate(
                    "new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(done))))",
                    Duration::from_millis(300),
                )
                .await;
            self.ready_tab(key).await;
            let (tab, loading) = {
                let world = self.world();
                let Some(tab) = world.browsers.get(key).and_then(|browser| browser.active()) else {
                    return Ok(());
                };
                (tab.id.clone(), tab.loading || tab.held.is_some())
            };
            if loading {
                match self.loaded(key, &tab).await {
                    Ok(Loaded::Unanswered(site)) => {
                        // The action itself is done, so this is not an error.
                        self.note(key, unanswered(&site));
                        return Ok(());
                    }
                    Ok(_) => {}
                    // The action closed the tab.
                    Err(_) => return Ok(()),
                }
            }
            if let Some(why) = self.take_blocked(key, &tab) {
                self.note(key, why);
            }
            // Requests the action caused, not ones a page always has open.
            let begun = Instant::now();
            let left = ANSWERED.saturating_sub(waited_for_data);
            let mut any = false;
            self.until(left, |world| {
                let tab = world.browsers.get(key)?.active()?;
                let open = tab.requests.values().any(|at| *at >= from);
                any |= open;
                (!open).then_some(())
            })
            .await;
            waited_for_data += begun.elapsed();
            if !loading && (!any || waited_for_data >= ANSWERED) {
                return Ok(());
            }
        }
        Ok(())
    }

    /// A tab the page has just opened is active before it can be used.
    async fn ready_tab(&self, key: &str) {
        self.until(Duration::from_secs(5), |world| {
            world
                .browsers
                .get(key)
                .and_then(|browser| browser.active())
                .is_none_or(|tab| tab.ready)
                .then_some(())
        })
        .await;
    }

    fn note(&self, key: &str, note: String) {
        if let Some(browser) = self.world().browsers.get_mut(key) {
            browser.note(note);
        }
    }

    pub(super) async fn screenshot(
        &self,
        key: &str,
        whole: bool,
        element: Option<&str>,
    ) -> Result<Value> {
        self.ready(key).await;
        let page = self.page(key)?;
        let node = element
            .filter(|text| !text.trim().is_empty())
            .map(|text| self.named(key, &page.session, text))
            .transpose()?;
        let picture = page.screenshot(whole, node).await?;
        if picture.cut {
            self.note(
                key,
                format!(
                    "The page is longer than one picture; this shows its first {} pixels.",
                    super::page::TALLEST
                ),
            );
        }
        let mut answer = self.answer(key).await;
        answer["mimeType"] = json!(picture.mime);
        answer["data"] = json!(picture.data);
        answer["width"] = json!(picture.width);
        answer["height"] = json!(picture.height);
        Ok(answer)
    }

    pub(super) fn logs(&self, key: &str, kind: &str, clear: bool) -> Result<Value> {
        self.any_page(key)?;
        let mut world = self.world();
        let tab = world
            .browsers
            .get_mut(key)
            .and_then(|browser| browser.active_mut())
            .ok_or(cdp::Gone)?;
        let log = match kind {
            "console" => &mut tab.console,
            "network" => &mut tab.network,
            _ => bail!("`kind` is console or network."),
        };
        // The newest that fit, in the order they came.
        let mut size = 0;
        let mut entries: Vec<Value> = log
            .entries
            .iter()
            .rev()
            .cloned()
            .map(|mut entry| {
                if let Some(fields) = entry.as_object_mut() {
                    fields.remove(REQUEST);
                }
                entry
            })
            .take_while(|entry| {
                size += entry.to_string().len();
                size <= LOG_LIMIT
            })
            .collect();
        entries.reverse();
        let dropped = log.dropped + (log.entries.len() - entries.len()) as u64;
        if clear {
            log.entries.clear();
            log.dropped = 0;
        }
        Ok(json!({"entries": entries, "dropped": dropped}))
    }

    pub(super) async fn evaluate(&self, key: &str, expression: &str) -> Result<Value> {
        if expression.trim().is_empty() {
            bail!("Give `expression`, the script to run in the page.");
        }
        self.ready(key).await;
        let page = self.page(key)?;
        // What a script does is not repeated: it may hold a password.
        self.step(key, "evaluate", "Run a script".into(), None);
        let value = page.evaluate(expression, Duration::from_secs(12)).await?;
        let size = value.to_string().len();
        if size > VALUE_LIMIT {
            bail!(
                "The script's value is {} KB; at most {} KB can be given back. Return only the part you need.",
                size / 1024,
                VALUE_LIMIT / 1024
            );
        }
        Ok(json!({"value": value}))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Go {
    To(String),
    Back,
    Forward,
    Reload,
}

fn unanswered(site: &str) -> String {
    format!(
        "The user has not answered yet whether {site} may open in the built-in browser; the question is still there. Tell them, go on with something else, and try again later."
    )
}

/// The step of writing `text`: what a password field gets is never said.
fn typing(element: &Element, text: &str) -> String {
    if element.secret {
        format!("Type into {}", element.called())
    } else if text.is_empty() {
        format!("Clear {}", element.called())
    } else {
        format!("Type \"{}\" into {}", cut(text, 60), element.called())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_are_read_as_agents_copy_them() {
        for text in ["e12", " e12 ", "ref=e12", "[ref=e12]"] {
            assert_eq!(node(text).unwrap(), 12, "{text}");
        }
        for text in ["", "12", "e", "e-1", "button", "e1x"] {
            assert!(node(text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_password_is_not_in_the_step() {
        let secret = Element {
            name: "Password".into(),
            secret: true,
            ..Element::default()
        };
        assert_eq!(typing(&secret, "hunter2"), "Type into \"Password\"");
        let plain = Element {
            name: "Email".into(),
            ..Element::default()
        };
        assert_eq!(typing(&plain, "a@b"), "Type \"a@b\" into \"Email\"");
        assert_eq!(typing(&plain, ""), "Clear \"Email\"");
    }

    #[test]
    fn parameters_read_as_the_contract_writes_them() {
        let act: Act = serde_json::from_value(
            json!({"action": "type", "ref": "e3", "text": "x", "submit": true, "callerSessionId": "s"}),
        )
        .unwrap();
        assert_eq!((act.element.as_deref(), act.submit), (Some("e3"), true));
        let open: Open = serde_json::from_value(json!({"url": "x", "newTab": true})).unwrap();
        assert!(open.new_tab && open.go.is_none());
    }

    #[test]
    fn sizes_and_failures_are_kept_sensible() {
        let view = sized(1, 90_000, f64::NAN);
        assert_eq!((view.width, view.height, view.scale), (100, 4096, 1.0));
        assert_eq!(sized(800, 600, 7.0).scale, 3.0);
        let said = load_failure(
            "http://me:secret@localhost:3000/",
            "net::ERR_CONNECTION_REFUSED",
        );
        assert_eq!(
            said,
            "Nothing answers at http://localhost:3000/. Is its server running, and on that port?"
        );
    }
}
