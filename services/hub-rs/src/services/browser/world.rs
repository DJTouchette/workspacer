//! What the hub knows of its browsers: each one's tabs, questions, watchers
//! and who is driving. Plain state behind one lock; nothing here waits or
//! talks to Chromium.
use super::snapshot::Called;
use super::{cdp::Cdp, chromium::Process, recordings, sites};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

/// The user's own browser.
pub(super) const YOU: &str = "_you";
/// Who drove last still counts as driving for this long.
const DRIVING: Duration = Duration::from_secs(3);
/// An agent's action this soon after the user's own input is not recorded.
const USER_PAUSES: Duration = Duration::from_secs(5);
/// A load this soon after the user's click or Enter is the user's.
const GESTURE: Duration = Duration::from_secs(1);
/// Console and network entries kept for a tab.
const LOGGED: usize = 300;
const NOTES: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Viewport {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}
impl Default for Viewport {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 800,
            scale: 1.0,
        }
    }
}

/// Entries in the order they came, the oldest dropped when there are many.
#[derive(Default)]
pub(super) struct Log {
    pub entries: VecDeque<Value>,
    pub dropped: u64,
}
impl Log {
    pub(super) fn push(&mut self, entry: Value) {
        if self.entries.len() == LOGGED {
            self.entries.pop_front();
            self.dropped += 1;
        }
        self.entries.push_back(entry);
    }
}

/// A question to the user: may this Site open?
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Ask {
    pub id: String,
    pub site: String,
    pub url: String,
    pub at: i64,
}

/// An agent's yes to a dialog its action brings up.
#[derive(Clone, Debug)]
pub(super) struct Accept {
    /// What to write in a prompt.
    pub text: String,
}

/// A page load Chromium holds until the user answers.
#[derive(Clone, Debug)]
pub(super) struct Held {
    /// Chromium's name for the paused request.
    pub request: String,
    pub ask: String,
    pub site: String,
}

pub(super) struct Tab {
    pub id: String,
    /// Chromium's names for it.
    pub target: String,
    pub session: String,
    /// Everything that guards it is on, and it may run.
    pub ready: bool,
    pub url: String,
    pub title: String,
    pub loading: bool,
    /// It was told to load a page and has not begun: `loading` says so already.
    pub expected: bool,
    /// The document is read, whatever else is still loading.
    pub parsed: bool,
    /// Counts the pages it has shown.
    pub pages: u64,
    /// Counts the looks at its history, of which the last one asked counts.
    pub looks: u64,
    pub back: bool,
    pub forward: bool,
    pub crashed: bool,
    pub held: Option<Held>,
    /// Why the last load was stopped, until someone is told.
    pub blocked: Option<String>,
    /// The load the user began, whose redirects are theirs too.
    pub users_load: String,
    /// Elements an agent may name: those of the snapshots of this page.
    pub refs: BTreeMap<u64, Called>,
    /// Scripts' requests that have no answer yet, and when they began.
    pub requests: BTreeMap<String, Instant>,
    pub console: Log,
    pub network: Log,
    pub viewport: Option<Viewport>,
}

impl Tab {
    pub(super) fn new(id: String, target: String, session: String, url: String) -> Self {
        Self {
            id,
            target,
            session,
            ready: false,
            url,
            title: String::new(),
            loading: false,
            expected: false,
            parsed: false,
            pages: 0,
            looks: 0,
            back: false,
            forward: false,
            crashed: false,
            held: None,
            blocked: None,
            users_load: String::new(),
            refs: BTreeMap::new(),
            requests: BTreeMap::new(),
            console: Log::default(),
            network: Log::default(),
            viewport: None,
        }
    }
    /// Its address for people; a new pop-up has none yet.
    pub(super) fn shown_url(&self) -> String {
        if self.url.is_empty() {
            "about:blank".into()
        } else {
            sites::shown(&self.url)
        }
    }
    fn json(&self, active: bool) -> Value {
        json!({
            "id": self.id,
            "url": self.shown_url(),
            "title": self.title,
            "active": active,
        })
    }
}

/// What to do with a page load.
#[derive(Debug, PartialEq)]
pub(super) enum Admission {
    Go,
    Stop(String),
    /// Hold it for the question with this id.
    Hold(Ask),
}

/// An agent's action, for the client to draw.
#[derive(Clone, Debug)]
pub(super) struct Shown {
    pub kind: String,
    pub label: String,
    pub position: Option<(f64, f64)>,
    pub at: i64,
}

/// One Session's browser. The record can outlive the browser itself: someone
/// may watch before there is one, and goes on watching after it closed.
#[derive(Default)]
pub(super) struct Browser {
    /// Chromium's name for its cookies and storage; none: not open.
    pub context: Option<String>,
    pub tabs: Vec<Tab>,
    pub active: String,
    next_tab: u32,
    pub viewport: Viewport,
    /// The size the watcher last asked for, so renewing a lease does not undo
    /// an agent's own `resize`.
    pub watched_size: Option<Viewport>,
    pub fitting: bool,
    /// Connections watching, and until when.
    pub leases: BTreeMap<u64, Instant>,
    pub allowed: BTreeSet<String>,
    pub refused: BTreeSet<String>,
    pub asks: Vec<Ask>,
    pub agent_at: Option<Instant>,
    pub user_at: Option<Instant>,
    pub gesture_at: Option<Instant>,
    pub step: Option<Shown>,
    pub error: String,
    pub notes: Vec<String>,
    pub recorder: Option<recordings::Recorder>,
    /// The user acted since the agent last did, so the page is theirs.
    pub held: bool,
    /// The tab's session whose frames Chromium sends.
    pub casting: String,
    /// Frames in a row that were not of the size asked for.
    pub misfits: u32,
    /// The latest frame, for a watcher who joins an idle page.
    pub frame: Option<Value>,
    /// When it came, until it was sent once more for whoever missed it.
    pub frame_at: Option<Instant>,
    pub seq: u64,
    /// When it was last of use to anyone.
    pub used: Option<Instant>,
    /// The hub has listed its Session, so its end shows.
    pub listed: bool,
    pub missing: u32,
    /// The state clients were last told.
    pub told: Value,
    /// What the action under way answers to a dialog; none: no.
    pub accepts: Option<Accept>,
    /// What was typed in password fields, to leave out of a pick.
    pub typed: super::pick::Typed,
    /// One agent action at a time.
    pub turn: Arc<tokio::sync::Mutex<()>>,
}

fn within(at: Option<Instant>, span: Duration, now: Instant) -> bool {
    at.is_some_and(|at| now.saturating_duration_since(at) < span)
}

impl Browser {
    pub(super) fn is_open(&self) -> bool {
        self.context.is_some()
    }
    pub(super) fn active(&self) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == self.active)
    }
    pub(super) fn active_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == self.active)
    }
    pub(super) fn tab(&mut self, session: &str) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.session == session)
    }
    pub(super) fn new_tab_id(&mut self) -> String {
        self.next_tab += 1;
        format!("t{}", self.next_tab)
    }
    pub(super) fn note(&mut self, note: impl Into<String>) {
        let note = note.into();
        if self.notes.len() < NOTES && self.notes.last() != Some(&note) {
            self.notes.push(note);
        }
    }
    pub(super) fn watched(&self) -> bool {
        !self.leases.is_empty()
    }
    /// None while the user drives, and after that until the agent acts again:
    /// a page left alone still changes (a caret blinks), and what the user
    /// wrote is on it.
    pub(super) fn recording(&self) -> Option<&recordings::Recorder> {
        self.recorder
            .as_ref()
            .filter(|recorder| !recorder.ended() && !self.held)
    }
    /// The user acted on the page.
    pub(super) fn user_acts(&mut self, now: Instant) {
        self.user_at = Some(now);
        self.held = true;
    }
    /// The agent acted, which takes the page back unless the user is still at it.
    pub(super) fn agent_acts(&mut self, now: Instant) {
        self.agent_at = Some(now);
        self.used = Some(now);
        self.held &= within(self.user_at, USER_PAUSES, now);
    }
    /// The user clicked, or pressed Enter, or typed an address.
    pub(super) fn gesture(&mut self, now: Instant) {
        self.gesture_at = Some(now);
        self.user_acts(now);
    }

    fn driver(&self, now: Instant) -> &'static str {
        let agent = self
            .agent_at
            .filter(|_| within(self.agent_at, DRIVING, now));
        let user = self.user_at.filter(|_| within(self.user_at, DRIVING, now));
        match (agent, user) {
            (Some(agent), Some(user)) if agent > user => "agent",
            (_, Some(_)) => "user",
            (Some(_), None) => "agent",
            (None, None) => "",
        }
    }

    pub(super) fn state(&self, key: &str, now: Instant) -> Value {
        let active = self.active();
        let mut state = json!({
            "sessionId": key,
            "open": self.is_open(),
            "tabs": self.tabs.iter().map(|tab| {
                let mut row = tab.json(tab.id == self.active);
                row["loading"] = json!(tab.loading);
                row
            }).collect::<Vec<_>>(),
            "canGoBack": active.is_some_and(|tab| tab.back),
            "canGoForward": active.is_some_and(|tab| tab.forward),
            "viewport": {
                "width": self.viewport.width,
                "height": self.viewport.height,
                "scale": self.viewport.scale,
            },
            "driver": self.driver(now),
            "asks": self.asks.iter().map(|ask| json!({
                "id": ask.id, "site": ask.site, "url": ask.url, "at": ask.at,
            })).collect::<Vec<_>>(),
        });
        if let Some(step) = &self.step {
            state["step"] = json!({"kind": step.kind, "label": step.label, "at": step.at});
            if let Some((x, y)) = step.position {
                state["step"]["x"] = json!(x);
                state["step"]["y"] = json!(y);
            }
        }
        if let Some(recorder) = &self.recorder {
            state["recording"] = json!(recorder.id());
            if self.held {
                state["recordingPaused"] = json!(true);
            }
        }
        if !self.error.is_empty() {
            state["error"] = json!(self.error);
        }
        state
    }

    /// `Page`, for an agent. Takes the notes gathered since the last one.
    pub(super) fn page(&mut self) -> Value {
        let notes = std::mem::take(&mut self.notes);
        let active = self.active();
        let mut page = json!({
            "url": active.map(Tab::shown_url).unwrap_or_default(),
            "title": active.map(|tab| tab.title.clone()).unwrap_or_default(),
            "tab": self.active,
            "tabs": self.tabs.iter()
                .map(|tab| tab.json(tab.id == self.active))
                .collect::<Vec<_>>(),
            "loading": active.is_some_and(|tab| tab.loading),
        });
        if !notes.is_empty() {
            page["note"] = json!(notes.join(" "));
        }
        page
    }

    /// Whether a load of `site` may go on. `load` is Chromium's name for the
    /// load, one for all its redirects.
    pub(super) fn admit(
        &mut self,
        session: &str,
        url: &str,
        load: &str,
        verdict: sites::Verdict,
        remembered: impl Fn(&str) -> Option<bool>,
        now: Instant,
    ) -> Admission {
        // A load the user began stays theirs through its redirects.
        let users = within(self.gesture_at, GESTURE, now);
        if let Some(tab) = self.tab(session) {
            if users {
                tab.users_load = load.to_owned();
            }
            tab.held = None;
        }
        let users = self
            .tab(session)
            .is_some_and(|tab| !load.is_empty() && tab.users_load == load);
        let admission = match verdict {
            sites::Verdict::Open => Admission::Go,
            sites::Verdict::Never(why) => Admission::Stop(why),
            sites::Verdict::Ask(site) => {
                if users {
                    self.allow(&site);
                }
                if self.allowed.contains(&site) {
                    Admission::Go
                } else if self.refused.contains(&site) || remembered(&site) == Some(false) {
                    Admission::Stop(refusal(&site))
                } else if remembered(&site) == Some(true) {
                    Admission::Go
                } else {
                    Admission::Hold(self.ask(site, url))
                }
            }
        };
        self.drop_idle_asks(match &admission {
            Admission::Hold(ask) => &ask.id,
            _ => "",
        });
        admission
    }

    /// Whether a page of `site` may be on show (its load was let through).
    pub(super) fn may_show(&self, site: &str, remembered: Option<bool>) -> bool {
        self.allowed.contains(site) || (remembered == Some(true) && !self.refused.contains(site))
    }

    pub(super) fn allow(&mut self, site: &str) {
        self.refused.remove(site);
        self.allowed.insert(site.to_owned());
    }
    pub(super) fn refuse(&mut self, site: &str) {
        self.allowed.remove(site);
        self.refused.insert(site.to_owned());
    }

    fn ask(&mut self, site: String, url: &str) -> Ask {
        if let Some(ask) = self.asks.iter().find(|ask| ask.site == site) {
            return ask.clone();
        }
        let ask = Ask {
            id: uuid::Uuid::new_v4().to_string(),
            site,
            url: sites::shown(url),
            at: now_ms(),
        };
        self.asks.push(ask.clone());
        ask
    }

    /// A question ends with the page load that asked it: its tab went
    /// elsewhere or was closed. `keep` has its load named next.
    pub(super) fn drop_idle_asks(&mut self, keep: &str) {
        let held: BTreeSet<&str> = self
            .tabs
            .iter()
            .filter_map(|tab| tab.held.as_ref())
            .map(|held| held.ask.as_str())
            .collect();
        self.asks
            .retain(|ask| ask.id == keep || held.contains(ask.id.as_str()));
    }

    /// Back to not open, for whoever goes on watching.
    pub(super) fn reset(&mut self) {
        let recorder = self.recorder.take();
        *self = Self {
            leases: std::mem::take(&mut self.leases),
            viewport: self.viewport,
            watched_size: self.watched_size,
            used: self.used,
            seq: self.seq,
            told: std::mem::take(&mut self.told),
            turn: self.turn.clone(),
            ..Self::default()
        };
        if let Some(recorder) = recorder {
            recorder.finish();
        }
    }
}

pub(super) fn refusal(site: &str) -> String {
    format!(
        "The user does not allow {site} in the built-in browser. Go on without it, or ask them to allow it."
    )
}

pub(super) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub(super) struct Running {
    pub cdp: Arc<Cdp>,
    /// Held to end it: dropping it ends Chromium.
    pub _process: Process,
    pub generation: u64,
}

#[derive(Default)]
pub(super) struct World {
    pub running: Option<Running>,
    pub generations: u64,
    pub browsers: BTreeMap<String, Browser>,
    /// When the last Browser was open.
    pub open_at: Option<Instant>,
}

impl World {
    /// The Browser a tab's session belongs to.
    pub(super) fn owner(&mut self, session: &str) -> Option<(&String, &mut Browser)> {
        self.browsers
            .iter_mut()
            .find(|(_, browser)| browser.tabs.iter().any(|tab| tab.session == session))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::browser::sites::Verdict;

    fn browser() -> Browser {
        let mut browser = Browser {
            context: Some("c".into()),
            ..Browser::default()
        };
        for session in ["s1", "s2"] {
            let id = browser.new_tab_id();
            browser.active = id.clone();
            browser
                .tabs
                .push(Tab::new(id, session.into(), session.into(), String::new()));
        }
        browser
    }
    fn site(name: &str) -> Verdict {
        Verdict::Ask(format!("https://{name}"))
    }
    fn hold(browser: &mut Browser, session: &str, ask: &Ask) {
        browser.tab(session).unwrap().held = Some(Held {
            request: "r".into(),
            ask: ask.id.clone(),
            site: ask.site.clone(),
        });
    }

    #[test]
    fn a_site_asks_once_and_the_question_ends_with_its_load() {
        let now = Instant::now();
        let mut b = browser();
        let nothing = |_: &str| None;
        let Admission::Hold(ask) = b.admit("s1", "https://a/x", "l1", site("a"), nothing, now)
        else {
            panic!()
        };
        hold(&mut b, "s1", &ask);
        // Another tab going there shares the question.
        let again = b.admit("s2", "https://a/y", "l2", site("a"), nothing, now);
        assert_eq!(again, Admission::Hold(ask.clone()));
        hold(&mut b, "s2", &ask);
        // One tab moves on; the other still waits.
        assert_eq!(
            b.admit("s1", "http://localhost/", "l3", Verdict::Open, nothing, now),
            Admission::Go
        );
        assert_eq!(b.asks.len(), 1);
        b.admit("s2", "http://localhost/", "l4", Verdict::Open, nothing, now);
        assert!(b.asks.is_empty());
        b.allow("https://a");
        assert_eq!(
            b.admit("s1", "https://a/", "l5", site("a"), nothing, now),
            Admission::Go
        );
    }

    #[test]
    fn a_remembered_answer_counts_until_this_browser_says_otherwise() {
        let now = Instant::now();
        let mut b = browser();
        let no = |_: &str| Some(false);
        assert!(matches!(
            b.admit("s1", "https://a/", "l", site("a"), no, now),
            Admission::Stop(why) if why.contains("https://a")
        ));
        // The user types the address: that is an answer too.
        b.gesture(now);
        assert_eq!(
            b.admit("s1", "https://a/", "l2", site("a"), no, now),
            Admission::Go
        );
        assert!(b.may_show("https://a", Some(false)));
        let yes = |_: &str| Some(true);
        assert_eq!(
            b.admit("s1", "https://b/", "l3", site("b"), yes, now + GESTURE),
            Admission::Go
        );
        b.refuse("https://b");
        assert!(matches!(
            b.admit("s1", "https://b/", "l4", site("b"), yes, now + GESTURE),
            Admission::Stop(_)
        ));
    }

    #[test]
    fn what_the_user_clicks_opens_with_its_redirects_and_nothing_later() {
        let now = Instant::now();
        let later = now + GESTURE;
        let mut b = browser();
        let nothing = |_: &str| None;
        b.gesture(now);
        b.admit("s1", "http://localhost/", "l1", Verdict::Open, nothing, now);
        assert_eq!(
            b.admit("s1", "https://a/", "l1", site("a"), nothing, later),
            Admission::Go
        );
        assert!(matches!(
            b.admit("s1", "https://b/", "l2", site("b"), nothing, later),
            Admission::Hold(_)
        ));
        // Never loaded, whoever asks.
        b.gesture(later);
        assert_eq!(
            b.admit(
                "s1",
                "file:///",
                "l3",
                Verdict::Never("no".into()),
                nothing,
                later
            ),
            Admission::Stop("no".into())
        );
    }

    #[test]
    fn the_driver_is_whoever_acted_last() {
        let start = Instant::now();
        let mut b = browser();
        assert_eq!(b.driver(start), "");
        b.agent_at = Some(start);
        assert_eq!(b.driver(start), "agent");
        b.user_at = Some(start + Duration::from_secs(1));
        assert_eq!(b.driver(start + Duration::from_secs(1)), "user");
        b.agent_at = Some(start + Duration::from_secs(2));
        assert_eq!(b.driver(start + Duration::from_secs(2)), "agent");
        assert_eq!(b.driver(start + Duration::from_secs(5)), "");
    }

    #[test]
    fn the_page_is_the_users_until_the_agent_acts_again() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let mut b = browser();
        b.agent_acts(start);
        assert!(!b.held);
        b.user_acts(after(1));
        b.agent_acts(after(2));
        assert!(b.held, "the user is still at it");
        b.agent_acts(after(60));
        assert!(!b.held);
    }

    #[test]
    fn a_closed_browser_forgets_all_but_its_watchers() {
        let mut b = browser();
        b.leases.insert(7, Instant::now());
        b.allow("https://a");
        b.viewport.width = 900;
        b.reset();
        assert!(!b.is_open() && b.tabs.is_empty() && b.allowed.is_empty());
        assert!(b.watched() && b.viewport.width == 900);
    }

    #[test]
    fn a_full_log_drops_the_oldest_and_counts_them() {
        let mut log = Log::default();
        for n in 0..LOGGED + 5 {
            log.push(json!(n));
        }
        assert_eq!((log.entries.len(), log.dropped), (LOGGED, 5));
        assert_eq!(log.entries[0], json!(5));
    }
}
