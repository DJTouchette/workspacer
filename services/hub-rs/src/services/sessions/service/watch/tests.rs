//! The delivery rules, with a scripted source and scripted sessions.
use super::*;
use anyhow::{anyhow, bail};
use serde_json::json;
use std::{collections::BTreeSet, sync::Mutex};

const EVERY: Duration = Duration::from_secs(120);

/// Sessions that are idle unless listed in `busy`; `outcome` is what a send
/// comes to (delivered when unset).
#[derive(Default)]
struct Desk {
    busy: Mutex<BTreeSet<String>>,
    outcome: Mutex<Option<fn() -> MessageOutcome>>,
    sent: Mutex<Vec<(String, String)>>,
}

impl Desk {
    fn sent(&self) -> Vec<(String, String)> {
        std::mem::take(&mut self.sent.lock().unwrap())
    }
}

impl Host for Desk {
    fn live(&self) -> Vec<String> {
        vec!["a".into(), "b".into()]
    }
    fn idle(&self, session: &str) -> bool {
        !self.busy.lock().unwrap().contains(session)
    }
    async fn send(&self, session: &str, text: &str) -> MessageOutcome {
        self.sent
            .lock()
            .unwrap()
            .push((session.into(), text.into()));
        let outcome = *self.outcome.lock().unwrap();
        match outcome {
            Some(outcome) => outcome(),
            None => MessageOutcome::Delivered(json!({"ok": true})),
        }
    }
}

/// Every subject's content is `text`; a session is told it until delivered.
struct Feed<'a, const TICKET: bool> {
    desk: &'a Desk,
    watching: Vec<(&'static str, &'static str)>,
    text: &'static str,
    /// This session starts working while the subject is being read.
    busy_during_fetch: Option<&'static str>,
    fetched: Mutex<Vec<String>>,
    told: Mutex<BTreeSet<(String, String, String)>>,
}

impl<'a, const TICKET: bool> Feed<'a, TICKET> {
    fn new(desk: &'a Desk, watching: &[(&'static str, &'static str)]) -> Self {
        Self {
            desk,
            watching: watching.to_vec(),
            text: "news",
            busy_during_fetch: None,
            fetched: Default::default(),
            told: Default::default(),
        }
    }
    fn fetched(&self) -> Vec<String> {
        std::mem::take(&mut self.fetched.lock().unwrap())
    }
}

impl<const TICKET: bool> Adapter for Feed<'_, TICKET> {
    const NAME: &'static str = if TICKET { "ticket" } else { "pull request" };
    type Snapshot = String;

    fn watched(&self, live: &[String]) -> Vec<Watched> {
        self.watching
            .iter()
            .filter(|(session, _)| live.iter().any(|id| id == session))
            .map(|(session, subject)| Watched {
                session: (*session).into(),
                subject: (*subject).into(),
                every: EVERY,
            })
            .collect()
    }
    async fn fetch(&self, subject: &str) -> Result<String> {
        self.fetched.lock().unwrap().push(subject.into());
        if let Some(session) = self.busy_during_fetch {
            self.desk.busy.lock().unwrap().insert(session.into());
        }
        match subject {
            "panics" => panic!("a bad reply"),
            "fails" => bail!("offline"),
            _ => Ok(self.text.into()),
        }
    }
    async fn observe(&self, session: &str, subject: &str, _: &String) {
        assert!((session, subject) != ("a", "panics for a"), "a bad row");
    }
    fn news(&self, session: &str, subject: &str, text: &String) -> Option<String> {
        let told = (session.into(), subject.into(), text.clone());
        (!self.told.lock().unwrap().contains(&told)).then(|| format!("{subject}: {text}"))
    }
    fn delivered(&self, session: &str, subject: &str, text: &String) {
        self.told
            .lock()
            .unwrap()
            .insert((session.into(), subject.into(), text.clone()));
    }
}

fn to(session: &str, text: &str) -> (String, String) {
    (session.into(), text.into())
}

#[test]
fn busy_or_blocked_sessions_are_not_idle() {
    assert!(idle(&json!({"mode": "input"})));
    assert!(!idle(&json!({"mode": "responding"})));
    assert!(!idle(
        &json!({"mode": "input", "pendingApproval": {"toolName": "Bash"}})
    ));
    assert!(!live(&json!({"mode": "input", "hub": "peer"})));
}

#[tokio::test(start_paused = true)]
async fn one_read_reaches_every_session_and_is_told_once() {
    let desk = Desk::default();
    let feed = Feed::<false>::new(&desk, &[("a", "x"), ("b", "x")]);
    let mut watch = Watch::default();
    watch.pass(&desk, &feed).await;
    assert_eq!(feed.fetched(), ["x"]);
    assert_eq!(desk.sent(), [to("a", "x: news"), to("b", "x: news")]);
    // Not due yet; then due, with nothing new.
    watch.pass(&desk, &feed).await;
    assert!(feed.fetched().is_empty());
    tokio::time::advance(NOTIFY_GAP).await;
    watch.pass(&desk, &feed).await;
    assert_eq!(feed.fetched(), ["x"]);
    assert!(desk.sent().is_empty());
}

#[tokio::test(start_paused = true)]
async fn two_sources_share_one_sessions_gap() {
    let desk = Desk::default();
    let prs = Feed::<false>::new(&desk, &[("a", "x")]);
    let tickets = Feed::<true>::new(&desk, &[("a", "x"), ("b", "x")]);
    let mut watch = Watch::default();
    watch.pass(&desk, &prs).await;
    watch.pass(&desk, &tickets).await;
    // Same subject name, another source: read on its own, and held back
    // only from the session that was just told something.
    assert_eq!(tickets.fetched(), ["x"]);
    assert_eq!(desk.sent(), [to("a", "x: news"), to("b", "x: news")]);
    tokio::time::advance(NOTIFY_GAP - Duration::from_secs(1)).await;
    watch.pass(&desk, &tickets).await;
    assert!(desk.sent().is_empty(), "still inside the gap");
    tokio::time::advance(EVERY).await;
    watch.pass(&desk, &tickets).await;
    assert_eq!(desk.sent(), [to("a", "x: news")], "held, not lost");
}

#[tokio::test(start_paused = true)]
async fn a_session_that_starts_working_during_the_read_is_not_interrupted() {
    let desk = Desk::default();
    let mut feed = Feed::<false>::new(&desk, &[("a", "x")]);
    feed.busy_during_fetch = Some("a");
    let mut watch = Watch::default();
    watch.pass(&desk, &feed).await;
    assert!(desk.sent().is_empty());
    feed.busy_during_fetch = None;
    desk.busy.lock().unwrap().clear();
    tokio::time::advance(EVERY).await;
    watch.pass(&desk, &feed).await;
    assert_eq!(desk.sent(), [to("a", "x: news")]);
}

#[tokio::test(start_paused = true)]
async fn only_a_delivered_message_is_recorded() {
    let desk = Desk::default();
    let feed = Feed::<false>::new(&desk, &[("a", "x")]);
    let mut watch = Watch::default();
    *desk.outcome.lock().unwrap() = Some(|| MessageOutcome::Rejected(anyhow!("no")));
    watch.pass(&desk, &feed).await;
    assert_eq!(desk.sent().len(), 1);
    // A refusal woke nobody: tried again as soon as it is next read.
    *desk.outcome.lock().unwrap() = Some(|| MessageOutcome::Uncertain(anyhow!("lost")));
    tokio::time::advance(EVERY).await;
    watch.pass(&desk, &feed).await;
    assert_eq!(desk.sent().len(), 1);
    // An unknown outcome may have: it waits the gap.
    *desk.outcome.lock().unwrap() = None;
    tokio::time::advance(EVERY).await;
    watch.pass(&desk, &feed).await;
    assert!(desk.sent().is_empty());
    tokio::time::advance(NOTIFY_GAP).await;
    watch.pass(&desk, &feed).await;
    assert_eq!(desk.sent().len(), 1);
    assert_eq!(feed.told.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_panic_stops_neither_the_other_watches_nor_the_next_pass() {
    let desk = Desk::default();
    let feed = Feed::<false>::new(
        &desk,
        &[
            ("a", "fails"),
            ("a", "panics"),
            ("a", "panics for a"),
            ("b", "panics for a"),
        ],
    );
    let tickets = Feed::<true>::new(&desk, &[("a", "x")]);
    let mut watch = Watch::default();
    watch.pass(&desk, &feed).await;
    watch.pass(&desk, &tickets).await;
    assert_eq!(
        desk.sent(),
        [to("b", "panics for a: news"), to("a", "x: news")]
    );
    assert_eq!(feed.fetched(), ["fails", "panics", "panics for a"]);
    // Not in a hot loop: what panicked or failed waits like any other.
    tokio::time::advance(TICK).await;
    watch.pass(&desk, &feed).await;
    assert!(feed.fetched().is_empty());
    tokio::time::advance(EVERY).await;
    watch.pass(&desk, &feed).await;
    assert_eq!(feed.fetched(), ["fails", "panics", "panics for a"]);
}

#[tokio::test(start_paused = true)]
async fn a_panic_while_sending_is_contained_and_waits_the_gap() {
    let desk = Desk::default();
    let feed = Feed::<false>::new(&desk, &[("a", "x"), ("b", "y")]);
    let mut watch = Watch::default();
    *desk.outcome.lock().unwrap() = Some(|| panic!("mid-send"));
    watch.pass(&desk, &feed).await;
    assert_eq!(desk.sent(), [to("a", "x: news"), to("b", "y: news")]);
    tokio::time::advance(EVERY).await;
    watch.pass(&desk, &feed).await;
    assert!(desk.sent().is_empty());
}
