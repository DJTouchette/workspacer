//! The hub's built-in browser as this window shows it
//! (`docs/architecture/browser.md`): what each session's browser is doing,
//! its live frames, the user's input to it, and recordings of agent runs.
//!
//! The controller keeps the state of every open browser in the view. Frames
//! do not go there: they arrive many times a second and only the browser
//! pane draws them, so they wait in a [`feed::Feed`] beside it, the newest
//! only, for the pane to take and decode.
pub mod address;
pub(crate) mod browser_controller;
pub mod feed;
pub mod frame;
pub mod input;
pub mod pick;
pub mod placement;
pub mod player;
pub mod runs;

pub use browser_controller::send_input;

use std::{collections::BTreeMap, sync::Arc};

/// The user's own browser, which belongs to no session.
pub const OWN: &str = "_you";

/// One tab of a browser.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tab {
    pub id: String,
    pub url: String,
    pub title: String,
    pub active: bool,
    pub loading: bool,
}

impl Tab {
    /// What the tab is called: its title, else its address.
    pub fn name(&self) -> &str {
        match (self.title.trim(), self.url.as_str()) {
            ("", "" | "about:blank") => "New tab",
            ("", url) => url,
            (title, _) => title,
        }
    }
}

/// Who acted on the page in the last few seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Driver {
    Agent,
    User,
    #[default]
    Nobody,
}

/// What the agent did last, and where on the page (CSS pixels).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Step {
    pub kind: String,
    pub label: String,
    pub at: u64,
    pub point: Option<(f32, f32)>,
}

impl Step {
    /// The step in words, `Click "Save"`.
    pub fn words(&self) -> String {
        let act = match self.kind.as_str() {
            "open" | "navigate" => "Open",
            "click" => "Click",
            "doubleClick" => "Double-click",
            "hover" => "Point at",
            "type" => "Type in",
            "press" => "Press",
            "select" => "Choose",
            "scroll" => "Scroll",
            "wait" => "Wait",
            "resize" => "Resize",
            "snapshot" => "Read the page",
            "screenshot" => "Take a screenshot",
            "evaluate" => "Run a script",
            "close" => "Close",
            other => other,
        };
        let label = self.label.trim();
        if label.is_empty() {
            act.to_owned()
        } else {
            // The hub already put it in words.
            label.to_owned()
        }
    }
}

/// A site the browser is waiting for the user's answer about.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SiteAsk {
    pub id: String,
    pub site: String,
    pub url: String,
    pub at: u64,
}

impl SiteAsk {
    /// The site as people say it: `example.com`, not `https://example.com`.
    /// Plain `http` is said, since it is the less usual and less safe one.
    pub fn name(&self) -> &str {
        site_name(&self.site)
    }
}

/// See [`SiteAsk::name`].
pub fn site_name(site: &str) -> &str {
    site.strip_prefix("https://").unwrap_or(site)
}

/// One session's browser (or the user's own), as the hub last described it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Browser {
    pub session: String,
    pub open: bool,
    pub tabs: Vec<Tab>,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    /// The page's size in CSS pixels, once known.
    pub viewport: Option<(f32, f32)>,
    pub driver: Driver,
    pub step: Option<Step>,
    pub asks: Vec<SiteAsk>,
    /// The recording being made.
    pub recording: Option<String>,
    /// The user took the page over, so none of it is kept for now.
    pub recording_paused: bool,
    pub error: Option<String>,
}

impl Browser {
    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs
            .iter()
            .find(|tab| tab.active)
            .or_else(|| self.tabs.first())
    }
}

/// A site the user has answered about for good.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Site {
    pub site: String,
    pub allowed: bool,
}

/// One recorded agent run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recording {
    pub id: String,
    pub session: String,
    pub title: String,
    pub url: String,
    pub started_at: u64,
    /// `None` while it is still being made.
    pub ended_at: Option<u64>,
    pub frames: usize,
    pub steps: usize,
    pub bytes: u64,
}

impl Recording {
    pub fn length_ms(&self) -> Option<u64> {
        self.ended_at.map(|end| end.saturating_sub(self.started_at))
    }
}

/// Every recording the hub keeps.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recordings {
    /// Newest first.
    pub list: Vec<Recording>,
    pub bytes: u64,
    pub keep_days: u32,
    /// New runs are recorded.
    pub on: bool,
}

/// Some of a recording's frames, and all its steps.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecordingPage {
    pub recording: Recording,
    /// The index of the first frame here.
    pub from: usize,
    /// Each frame's time from the start, in milliseconds, still encoded.
    pub frames: Vec<(u64, frame::RawFrame)>,
    pub steps: Vec<Step>,
    /// The frame to ask for next, or `None` at the end.
    pub next: Option<usize>,
}

/// The browser part of the published view.
#[derive(Clone, Debug, Default)]
pub struct BrowserState {
    /// `None` until the hub has said whether it can run a browser.
    pub available: Option<bool>,
    /// Why it cannot.
    pub reason: String,
    /// Every open browser, by session (or [`OWN`]).
    pub browsers: BTreeMap<String, Arc<Browser>>,
    /// What this window asked of a browser and the hub refused.
    pub refused: BTreeMap<String, String>,
    pub sites: Arc<Vec<Site>>,
    /// `None` until read.
    pub recordings: Option<Arc<Recordings>>,
    pub recordings_error: Option<String>,
    /// Recordings being deleted.
    pub deleting: bool,
    pub feed: Arc<feed::Feed>,
}

impl BrowserState {
    pub fn browser(&self, session: &str) -> Option<&Browser> {
        self.browsers.get(session).map(Arc::as_ref)
    }

    /// How many sites are waiting for an answer in this browser.
    pub fn asks(&self, session: &str) -> usize {
        self.browser(session).map_or(0, |b| b.asks.len())
    }
}

/// Where to send a tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Go {
    Url(String),
    /// A page of its own, in a new tab. Without an address, an empty one.
    NewTab(Option<String>),
    Back,
    Forward,
    Reload,
    Tab(String),
    CloseTab(String),
}

#[derive(Clone, Debug)]
pub enum Command {
    /// Show this browser: stream its frames until [`Command::Hide`]. A size
    /// lays the page out to it; without one the page keeps the size it has.
    Watch {
        session: String,
        size: Option<(u32, u32)>,
        /// Picture pixels per CSS pixel.
        scale: f32,
    },
    Hide {
        session: String,
    },
    Navigate {
        session: String,
        go: Go,
    },
    /// The feed holds input for this browser.
    Input {
        session: String,
    },
    /// What is at a point of the page, in CSS pixels. `full`: all that is
    /// told of it, with a picture. Only the pane that asked hears.
    Pick {
        session: String,
        at: (f32, f32),
        full: bool,
        reply: async_channel::Sender<Result<pick::Picked, String>>,
    },
    DecideSite {
        session: String,
        id: String,
        allow: bool,
        remember: bool,
    },
    ForgetSite {
        site: String,
    },
    /// Close the browser, tabs and all.
    End {
        session: String,
    },
    /// Read the recordings again.
    Recordings,
    /// Read frames of one recording. The answer goes to `reply` and nowhere
    /// else: it is megabytes that only the player holds.
    Recording {
        id: String,
        from: usize,
        reply: async_channel::Sender<Result<RecordingPage, String>>,
    },
    /// Delete these recordings, or all of them.
    DeleteRecordings {
        ids: Option<Vec<String>>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_reads_as_words() {
        let step = |kind: &str, label: &str| Step {
            kind: kind.into(),
            label: label.into(),
            ..Default::default()
        };
        let typed = "Type \"me\" into \"Email\"";
        assert_eq!(step("type", typed).words(), typed);
        assert_eq!(step("snapshot", "").words(), "Read the page");
        assert_eq!(step("dance", "").words(), "dance");
    }

    #[test]
    fn a_site_is_said_without_https_but_with_http() {
        assert_eq!(site_name("https://example.com"), "example.com");
        assert_eq!(site_name("http://example.com:81"), "http://example.com:81");
    }
}
