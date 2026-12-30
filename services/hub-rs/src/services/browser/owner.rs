//! What the user does: watch any Browser, drive it, answer for Sites.
use super::{
    agent::{Go, sized},
    keys::{self, Press},
    service::{Browsers, Listed},
    sites::{self, Verdict},
    world::{Viewport, YOU},
};
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Instant};

/// Input events in one call, and characters of one paste.
const EVENTS: usize = 500;
const PASTE: usize = 1024 * 1024;

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Navigate {
    pub session_id: String,
    pub url: Option<String>,
    pub go: Option<String>,
    pub tab: Option<String>,
    pub new_tab: bool,
    pub close_tab: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Watch {
    pub session_id: String,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub scale: Option<f64>,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub(super) enum Input {
    Mouse {
        kind: Mouse,
        x: f64,
        y: f64,
        #[serde(default)]
        button: Option<Button>,
        #[serde(default)]
        clicks: Option<u32>,
        #[serde(default)]
        modifiers: u32,
    },
    Wheel {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        #[serde(default)]
        modifiers: u32,
    },
    Key {
        key: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        modifiers: u32,
    },
    Text {
        text: String,
    },
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mouse {
    Move,
    Down,
    Up,
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Button {
    Left,
    Middle,
    Right,
}
impl Button {
    fn name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Middle => "middle",
            Self::Right => "right",
        }
    }
    /// CDP's bit for one held down.
    fn bit(self) -> u32 {
        match self {
            Self::Left => 1,
            Self::Right => 2,
            Self::Middle => 4,
        }
    }
}

impl Input {
    /// The CDP calls it is. The button a move holds down, if any, is the
    /// client's to say.
    fn calls(&self) -> Vec<(&'static str, Value)> {
        const MOUSE: &str = "Input.dispatchMouseEvent";
        match self {
            Self::Mouse {
                kind,
                x,
                y,
                button,
                clicks,
                modifiers,
            } => {
                let button = match kind {
                    Mouse::Move => *button,
                    _ => Some(button.unwrap_or(Button::Left)),
                };
                vec![(
                    MOUSE,
                    json!({
                        "type": match kind {
                            Mouse::Move => "mouseMoved",
                            Mouse::Down => "mousePressed",
                            Mouse::Up => "mouseReleased",
                        },
                        "x": x, "y": y,
                        "button": button.map_or("none", Button::name),
                        "buttons": button.filter(|_| *kind != Mouse::Up).map_or(0, Button::bit),
                        "clickCount": if *kind == Mouse::Move { 0 } else { clicks.unwrap_or(1).clamp(1, 3) },
                        "modifiers": modifiers & 15,
                    }),
                )]
            }
            Self::Wheel {
                x,
                y,
                dx,
                dy,
                modifiers,
            } => vec![(
                MOUSE,
                json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy,
                    "modifiers": modifiers & 15}),
            )],
            Self::Key {
                key,
                text,
                modifiers,
            } => keys::events(&Press {
                key: key.clone(),
                text: text.clone().unwrap_or_default(),
                modifiers: modifiers & 15,
            })
            .map(|event| ("Input.dispatchKeyEvent", event))
            .into(),
            Self::Text { text } => vec![("Input.insertText", json!({"text": text}))],
        }
    }
    /// It may open a page, which the user then asked for.
    fn opens(&self) -> bool {
        match self {
            Self::Mouse { kind, .. } => *kind != Mouse::Move,
            Self::Key { key, .. } => key == "Enter",
            _ => false,
        }
    }
    /// The pointer passing over the page is not driving it.
    fn drives(&self) -> bool {
        !matches!(
            self,
            Self::Mouse {
                kind: Mouse::Move,
                ..
            }
        )
    }
    fn check(&self) -> Result<()> {
        let finite = match self {
            Self::Mouse { x, y, .. } => x.is_finite() && y.is_finite(),
            Self::Wheel { x, y, dx, dy, .. } => [x, y, dx, dy].iter().all(|n| n.is_finite()),
            Self::Key { key, .. } => !key.is_empty() && key.len() <= 64,
            Self::Text { text } => text.len() <= PASTE,
        };
        if !finite {
            bail!("An input event is not valid.");
        }
        Ok(())
    }
}

impl Browsers {
    pub(super) fn list(&self) -> Value {
        let now = Instant::now();
        let browsers: Vec<Value> = self
            .world()
            .browsers
            .iter()
            .filter(|(_, browser)| browser.is_open() || !browser.error.is_empty())
            .map(|(key, browser)| browser.state(key, now))
            .collect();
        let mut list = json!({
            "available": true,
            "browsers": browsers,
            "sites": self.sites.list(),
        });
        if let Some(reason) = self.unavailable() {
            list["available"] = json!(false);
            list["reason"] = json!(reason);
        }
        list
    }

    /// The Browser a call names: the user's own, one that is open, or that of
    /// a Session this hub runs.
    fn known(&self, key: &str) -> Result<Listed> {
        if key == YOU {
            return Ok(Listed::Running);
        }
        let listed = self.listed(key);
        let open = |browser: &super::world::Browser| browser.is_open();
        if listed == Listed::Unknown && !self.world().browsers.get(key).is_some_and(open) {
            bail!("This Workspacer runs no session with that id, so it has no browser here.");
        }
        Ok(listed)
    }

    pub(super) async fn navigate(self: &Arc<Self>, params: Navigate) -> Result<Value> {
        let key = params.session_id.trim();
        if self.known(key)? == Listed::Ended {
            bail!(
                "This session is not running, so it has no browser. Use your own browser instead."
            );
        }
        let given = [
            params.url.is_some(),
            params.go.is_some(),
            params.tab.is_some(),
            params.close_tab.is_some(),
        ];
        match given.iter().filter(|given| **given).count() {
            0 if params.new_tab => {}
            1 => {}
            _ => bail!("Give one of `url`, `go`, `tab`, `newTab` or `closeTab`."),
        }
        if let Some(tab) = &params.close_tab {
            self.close_tab(key, tab).await?;
        } else if let Some(tab) = &params.tab {
            self.show_tab(key, tab)?;
        } else {
            let go = match (&params.url, params.go.as_deref()) {
                (Some(url), _) => {
                    let url = sites::parse(url)?;
                    match sites::judge(&url, &self.own()) {
                        Verdict::Never(why) => bail!(why),
                        Verdict::Open => Some((url, None)),
                        Verdict::Ask(site) => Some((url, Some(site))),
                    }
                    .map(|(url, site)| (Go::To(url.to_string()), site))
                }
                (None, Some("back")) => Some((Go::Back, None)),
                (None, Some("forward")) => Some((Go::Forward, None)),
                (None, Some("reload")) => Some((Go::Reload, None)),
                (None, Some(_)) => bail!("`go` is back, forward or reload."),
                (None, None) => None,
            };
            let was_open = self
                .world()
                .browsers
                .get(key)
                .is_some_and(|browser| browser.active().is_some());
            if !was_open && matches!(go, Some((Go::Back | Go::Forward | Go::Reload, _))) {
                bail!("No page is open here. Type an address first.");
            }
            self.open_browser(key).await?;
            if params.new_tab && was_open {
                self.new_tab(key).await?;
            }
            if let Some((go, site)) = go {
                self.users(key, |browser| {
                    // Typing an address is the user's answer for its Site.
                    if let Some(site) = &site {
                        browser.allow(site);
                    }
                });
                self.leave(key)?;
                // The page loads while the client already shows its state.
                let (service, key) = (self.clone(), key.to_owned());
                tokio::spawn(async move {
                    let failed = match service.load(&key, go).await {
                        Ok(failed) => failed,
                        Err(error) => Some(error.to_string()),
                    };
                    if let Some(browser) = service.world().browsers.get_mut(&key) {
                        let blocked = browser.active_mut().and_then(|tab| tab.blocked.take());
                        if let Some(why) = blocked.or(failed) {
                            browser.error = why;
                        }
                    }
                    service.changed(&key);
                });
            }
            self.changed(key);
        }
        Ok(self.state(key))
    }

    /// The user acted on purpose just now.
    fn users(&self, key: &str, then: impl FnOnce(&mut super::world::Browser)) {
        if let Some(browser) = self.world().browsers.get_mut(key) {
            browser.gesture(Instant::now());
            browser.used = Some(Instant::now());
            then(browser);
        }
    }

    pub(super) fn watch(self: &Arc<Self>, connection: u64, params: &Watch) -> Result<Value> {
        let key = params.session_id.trim();
        if self.known(key)? == Listed::Ended {
            return Ok(self.state(key));
        }
        let joined = {
            let mut world = self.world();
            let browser = world.browsers.entry(key.to_owned()).or_default();
            let until = Instant::now() + self.host.tuning.lease;
            browser.used = Some(Instant::now());
            browser.leases.insert(connection, until);
            let size = |n: f64| n.round().clamp(0.0, 10_000.0) as u32;
            if let (Some(width), Some(height)) = (params.width, params.height) {
                let scale = params.scale.unwrap_or(browser.viewport.scale);
                let wanted: Viewport = sized(size(width), size(height), scale);
                if browser.watched_size != Some(wanted) {
                    browser.watched_size = Some(wanted);
                    browser.viewport = wanted;
                }
            }
            browser.frame.is_some()
        };
        self.fit(key);
        self.cast(key);
        if joined {
            self.repeat_frame(key);
        }
        self.changed(key);
        Ok(self.state(key))
    }

    pub(super) fn unwatch(&self, connection: u64, key: &str) -> Value {
        if let Some(browser) = self.world().browsers.get_mut(key.trim()) {
            browser.leases.remove(&connection);
        }
        self.cast(key.trim());
        json!({"ok": true})
    }

    /// Hand the user's input to the active tab. Nothing here waits, so calls
    /// made one after another reach the page in that order.
    pub(super) fn input(&self, key: &str, events: Vec<Value>) -> Result<Value> {
        if events.len() > EVENTS {
            bail!("Too many input events in one call; send at most {EVENTS}.");
        }
        let events = events
            .into_iter()
            .map(|event| {
                // Its contents may be a password, so an error never has them.
                let event: Input = serde_json::from_value(event)
                    .map_err(|_| anyhow::anyhow!("An input event is not valid."))?;
                event.check().map(|()| event)
            })
            .collect::<Result<Vec<_>>>()?;
        let page = self.page(key)?;
        for event in &events {
            if event.drives()
                && let Some(browser) = self.world().browsers.get_mut(key)
            {
                let now = Instant::now();
                browser.user_acts(now);
                if event.opens() {
                    browser.gesture(now);
                }
            }
            for (method, params) in event.calls() {
                page.cdp.notify(&page.session, method, params);
            }
        }
        self.changed(key);
        Ok(json!({"ok": true}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::browser::keys::SHIFT;

    fn input(value: Value) -> Input {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn input_reads_as_the_contract_writes_it() {
        let down = input(
            json!({"type": "mouse", "kind": "down", "x": 5, "y": 6.5, "clicks": 2,
            "modifiers": 8}),
        );
        assert!(down.opens() && down.drives());
        let calls = down.calls();
        assert_eq!(
            calls[0].1,
            json!({"type": "mousePressed", "x": 5.0, "y": 6.5, "button": "left", "buttons": 1,
                "clickCount": 2, "modifiers": 8})
        );
        let moved = input(json!({"type": "mouse", "kind": "move", "x": 5, "y": 6}));
        assert!(!moved.opens() && !moved.drives());
        assert_eq!(moved.calls()[0].1["button"], "none");
        let dragged = input(json!({"type": "mouse", "kind": "move", "x": 5, "y": 6,
            "button": "right"}));
        assert_eq!(dragged.calls()[0].1["buttons"], 2);
        let up = input(json!({"type": "mouse", "kind": "up", "x": 5, "y": 6, "button": "middle"}));
        assert_eq!(
            (&up.calls()[0].1["button"], &up.calls()[0].1["buttons"]),
            (&json!("middle"), &json!(0))
        );
        let wheel = input(json!({"type": "wheel", "x": 1, "y": 2, "dx": 0, "dy": -120}));
        assert!(wheel.drives() && !wheel.opens());
        assert_eq!(wheel.calls()[0].1["deltaY"], -120.0);
        let key = input(json!({"type": "key", "key": "A", "text": "A", "modifiers": 8}));
        let calls = key.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].1["text"], "A");
        assert_eq!(calls[0].1["modifiers"], SHIFT);
        assert!(input(json!({"type": "key", "key": "Enter"})).opens());
        let paste = input(json!({"type": "text", "text": "two words"}));
        assert_eq!(
            paste.calls(),
            [("Input.insertText", json!({"text": "two words"}))]
        );
    }

    #[test]
    fn input_that_makes_no_sense_is_refused() {
        for value in [
            json!({"type": "mouse", "kind": "drag", "x": 1, "y": 1}),
            json!({"type": "mouse", "kind": "down", "x": 1}),
            json!({"type": "mouse", "kind": "down", "x": 1, "y": 1, "button": "fourth"}),
            json!({"type": "key"}),
            json!({"type": "touch"}),
        ] {
            assert!(
                serde_json::from_value::<Input>(value.clone()).is_err(),
                "{value}"
            );
        }
        assert!(input(json!({"type": "key", "key": ""})).check().is_err());
        assert!(
            input(json!({"type": "text", "text": "x".repeat(PASTE + 1)}))
                .check()
                .is_err()
        );
    }
}
