//! Watching what sessions are linked to, and telling their agents what is
//! new. One [`Watch`] serves every source of news; a source (pull requests,
//! tickets) is an [`Adapter`] that says what to read and what it means.
//!
//! The rules live here, so they hold whatever the source:
//!
//! - a subject is read once however many sessions watch it, and each of them
//!   is considered with what was read;
//! - an agent is told only while it is idle, judged when the message is
//!   about to go out, not when the pass began;
//! - a session is told something at most every [`NOTIFY_GAP`], whichever
//!   source it comes from, and not right after a ticket decision either
//!   (`pace`);
//! - what a session was told is recorded only once it was delivered;
//! - a panic ends the step it happened in: the hub and every other subject,
//!   session and source go on, and the subject waits its usual interval.
use super::{
    Sessions, pace::Pace, pull_request_watch::PullRequests, send::MessageOutcome,
    ticket_watch::Tickets,
};
use crate::services::{
    sessions::row::SessionRow,
    workspace::tickets::{self, tracker::TrackerId},
};
use anyhow::Result;
use claudemon::session::Delivery;
use futures_util::FutureExt;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    future::Future,
    panic::AssertUnwindSafe,
    sync::Arc,
    time::Duration,
};
use tokio::time::Instant;

const TICK: Duration = Duration::from_secs(60);
pub(super) const NOTIFY_GAP: Duration = Duration::from_secs(5 * 60);

/// One session watching one subject.
pub(super) struct Watched {
    pub session: String,
    /// What is read, as its adapter names it (a pull request's URL). Equal
    /// subjects are read once.
    pub subject: String,
    /// How often this session wants it read; the shortest wins.
    pub every: Duration,
}

/// One source of news.
pub(super) trait Adapter: Sync {
    /// Names the source in logs, and keeps its subjects apart from others'.
    const NAME: &'static str;
    /// What one read of a subject brings.
    type Snapshot: Send + Sync;

    /// What each of the `live` sessions watches.
    fn watched(&self, live: &[String]) -> Vec<Watched>;

    /// Read a subject. An error is tried again when it is next due.
    fn fetch(&self, subject: &str) -> impl Future<Output = Result<Self::Snapshot>> + Send;

    /// Record what was read for `session`, whether or not it is told: the
    /// state its row shows, and a first read's baseline.
    fn observe(
        &self,
        session: &str,
        subject: &str,
        snapshot: &Self::Snapshot,
    ) -> impl Future<Output = ()> + Send;

    /// What `session` has not been told yet, as the message to send. Asked
    /// only when it can be sent now.
    fn news(&self, session: &str, subject: &str, snapshot: &Self::Snapshot) -> Option<String>;

    /// `session` got the news of `snapshot`: from here on it is not news.
    fn delivered(&self, session: &str, subject: &str, snapshot: &Self::Snapshot);
}

/// Where the sessions are and how they are reached: [`Sessions`], or a
/// stand-in in tests.
pub(super) trait Host: Sync {
    /// The local sessions still running.
    fn live(&self) -> Vec<String>;
    /// Whether `session` can take a message now without interrupting it.
    fn idle(&self, session: &str) -> bool;
    fn tell(&self, session: &str, text: &str) -> impl Future<Output = MessageOutcome> + Send;
}

impl Host for Sessions {
    fn live(&self) -> Vec<String> {
        let rows = self.rows.read().unwrap();
        rows.iter()
            .filter(|(_, row)| live(row))
            .map(|(id, _)| id.to_string())
            .collect()
    }

    fn idle(&self, session: &str) -> bool {
        let rows = self.rows.read().unwrap();
        rows.get(session).is_some_and(|row| live(row) && idle(row))
    }

    async fn tell(&self, session: &str, text: &str) -> MessageOutcome {
        self.send_message(
            session,
            Some(text),
            Delivery::default(),
            None,
            None,
            &[],
            false,
        )
        .await
    }
}

/// The session can take a message without interrupting anything.
fn idle(row: &Value) -> bool {
    let mode = row["mode"].as_str().unwrap_or("");
    !matches!(
        mode,
        "responding" | "working" | "thinking" | "streaming" | "running" | "stopped"
    ) && !SessionRow::new(row).status_ended()
        && row["pendingApproval"].is_null()
        && row["pendingQuestions"].is_null()
}

pub(super) fn live(row: &Value) -> bool {
    let row = SessionRow::new(row);
    !row.ended() && !row.is_remote()
}

/// When each key was last done, for work that repeats at an interval.
pub(super) struct Timers<K>(HashMap<K, Instant>);

impl<K> Default for Timers<K> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<K: Eq + std::hash::Hash> Timers<K> {
    pub(super) fn due(&self, key: &K, every: Duration) -> bool {
        self.0.get(key).is_none_or(|at| at.elapsed() >= every)
    }

    pub(super) fn mark(&mut self, key: K) {
        self.0.insert(key, Instant::now());
    }

    pub(super) fn retain(&mut self, keep: impl Fn(&K, Instant) -> bool) {
        self.0.retain(|key, at| keep(key, *at));
    }
}

/// The sessions whose turn ended since the watch last looked.
#[derive(Default)]
pub(super) struct TurnEnds {
    sessions: std::sync::Mutex<BTreeSet<String>>,
    wake: tokio::sync::Notify,
}

impl TurnEnds {
    pub(super) fn mark(&self, session: &str) {
        self.sessions.lock().unwrap().insert(session.to_owned());
        self.wake.notify_one();
    }

    pub(super) fn take(&self) -> BTreeSet<String> {
        std::mem::take(&mut self.sessions.lock().unwrap())
    }
}

/// Runs one step of the watch. `None`: it panicked, which was logged.
pub(super) async fn contained<T>(step: &str, work: impl Future<Output = T>) -> Option<T> {
    match AssertUnwindSafe(work).catch_unwind().await {
        Ok(done) => Some(done),
        Err(panic) => {
            let reason = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("no reason given");
            tracing::error!(step, reason, "link watch step panicked; the watch goes on");
            None
        }
    }
}

/// What the watch remembers between passes, shared by every source.
#[derive(Default)]
pub(super) struct Watch {
    /// When each (source, subject) was last read.
    fetched: Timers<(&'static str, String)>,
    /// When each session was last told something, by any source or by
    /// another teller.
    pace: Arc<Pace>,
}

impl Watch {
    pub(super) fn new(pace: Arc<Pace>) -> Self {
        Self {
            pace,
            ..Self::default()
        }
    }

    /// Read `adapter`'s due subjects and tell the sessions watching them.
    pub(super) async fn pass<A: Adapter>(&mut self, host: &impl Host, adapter: &A) {
        let Some(watched) = contained(A::NAME, async { adapter.watched(&host.live()) }).await
        else {
            return;
        };
        let mut subjects: BTreeMap<String, (Duration, Vec<String>)> = BTreeMap::new();
        for Watched {
            session,
            subject,
            every,
        } in watched
        {
            let (shortest, sessions) = subjects.entry(subject).or_insert((every, Vec::new()));
            *shortest = every.min(*shortest);
            sessions.push(session);
        }
        self.fetched
            .retain(|(source, subject), _| *source != A::NAME || subjects.contains_key(subject));
        for (subject, (every, sessions)) in subjects {
            let key = (A::NAME, subject.clone());
            if !self.fetched.due(&key, every) {
                continue;
            }
            // Before the read, so one that fails or panics waits its turn.
            self.fetched.mark(key);
            let snapshot = match contained(A::NAME, adapter.fetch(&subject)).await {
                Some(Ok(snapshot)) => snapshot,
                Some(Err(error)) => {
                    tracing::debug!(source = A::NAME, %subject, %error, "not read");
                    continue;
                }
                None => continue,
            };
            for session in sessions {
                contained(
                    A::NAME,
                    self.tell(host, adapter, &session, &subject, &snapshot),
                )
                .await;
            }
        }
    }

    async fn tell<A: Adapter>(
        &mut self,
        host: &impl Host,
        adapter: &A,
        session: &str,
        subject: &str,
        snapshot: &A::Snapshot,
    ) {
        adapter.observe(session, subject, snapshot).await;
        // Nothing is awaited between these checks and the send.
        if !self.pace.free(session, NOTIFY_GAP) || !host.idle(session) {
            return;
        }
        let Some(text) = adapter.news(session, subject, snapshot) else {
            return;
        };
        // From before the send: one that panics or whose outcome is unknown
        // may have woken the session, and is not repeated right away.
        let Some(turn) = self.pace.turn(session, NOTIFY_GAP) else {
            return;
        };
        match host.tell(session, &text).await {
            MessageOutcome::Delivered(_) => adapter.delivered(session, subject, snapshot),
            MessageOutcome::Rejected(_) => turn.refused(),
            MessageOutcome::Uncertain(_) => {}
        }
    }
}

impl Sessions {
    /// Watches every source for as long as the session service runs.
    pub(super) async fn run_link_watch(
        self: Arc<Self>,
        tickets: Option<Arc<tickets::Service>>,
        pace: Arc<Pace>,
    ) {
        let mut watch = Watch::new(pace);
        let mut pull_requests = self
            .pull_requests
            .clone()
            .map(|service| PullRequests::new(&self, service));
        // One for each tracker: a slow or failing one does not hold up news
        // from the others' for longer than its own reads take.
        let mut tickets: Vec<Tickets> = tickets
            .zip(self.references.clone())
            .into_iter()
            .flat_map(|(service, references)| {
                TrackerId::ALL.map(|on| {
                    let record = self.config_dir.as_ref();
                    let record = record.map(|dir| {
                        dir.join(match on {
                            TrackerId::Jira => "ticket-watch.json".to_owned(),
                            _ => format!("ticket-watch-{}.json", on.id()),
                        })
                    });
                    Tickets::new(on, &self, service.clone(), references.clone(), record)
                })
            })
            .collect();
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let ticked = tokio::select! {
                _ = tick.tick() => true,
                () = self.turn_ends.wake.notified() => false,
            };
            let turned = self.turn_ends.take();
            if let Some(pull_requests) = &mut pull_requests {
                contained("pull request auto-link", async {
                    pull_requests.turns_ended(&turned);
                    pull_requests.auto_link().await;
                })
                .await;
                watch.pass(&*self, pull_requests).await;
                contained("merged sessions", self.finish_merged(&watch.pace)).await;
            }
            if !ticked {
                continue;
            }
            for tickets in &mut tickets {
                contained("tickets", tickets.look()).await;
                watch.pass(&*self, tickets).await;
            }
        }
    }
}

#[cfg(test)]
mod tests;
