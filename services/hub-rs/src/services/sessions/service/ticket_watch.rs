//! Tickets as a source of the link watch (`watch`, which holds the
//! rules for when an agent is told): what changed on a ticket attached to a
//! session is news to its agent, when the user attached it or unmuted it
//! (`session_references`) and `tickets.notifyAgent` is on.
//!
//! News are the comments, moves and new descriptions somebody made, other
//! than through this hub (`tickets::ledger`). What the user does on the
//! tracker's own site is news: the agent cannot know of it.
//!
//! There is one [`Tickets`] for each tracker, with a pace and a record of its
//! own. Reading is cheap when nothing happens: one search answers for every
//! Jira ticket (GitLab and Gitea are asked for each), and only those whose
//! `updated` moved are read in full. A failed read is never news, and
//! nothing is asked of a tracker while it limits requests.
//!
//! What an agent knows of a ticket is its [`Known`], kept in
//! `<config>/ticket-watch.json` (`ticket-watch-gitlab.json`, …). The first read starts it, and it moves on
//! only when the agent was told (or there is nothing to tell), so a busy
//! agent or a restarted hub loses nothing.
use super::{
    Sessions,
    watch::{Adapter, Host, Timers, Watched},
};
use crate::services::{
    sessions::{
        link_updates::{self, TICKET},
        session_references::SessionReferences,
    },
    shell::config::atomic_bytes,
    workspace::tickets::{
        Service,
        changes::{self, BATCH, Detail, Remark},
        ledger::Change,
        model::StatusCategory,
        tracker::TrackerId,
    },
};
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::time::Instant;

const READ_EVERY: Duration = Duration::from_secs(2 * 60);
/// Each read starts a process.
const ACLI_EVERY: Duration = Duration::from_secs(5 * 60);
/// A finished ticket rarely changes, and one we are not shown rarely
/// appears.
const SETTLED_EVERY: Duration = Duration::from_secs(30 * 60);
const LONGEST_WAIT: Duration = Duration::from_secs(30 * 60);
/// The trackers' own clocks may differ by this much (ms).
const CLOCK_SLACK: i64 = 5 * 60 * 1000;
/// Tickets read in full in one pass; the others follow in the next ones.
const DETAILS_PER_PASS: usize = 10;
/// What is known of tickets is kept for this many (session, ticket) pairs.
const MAX_KNOWN: usize = 2_000;
const MESSAGE_LIMIT: usize = 8_000;
/// A new description is quoted this far: the comments beside it matter too.
const DESCRIPTION_LIMIT: usize = 2_000;

/// What a session's agent knows of one ticket.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Known {
    /// The ticket's page, which says the site too.
    page: String,
    /// The tracker's `updated`, as it was then.
    updated: String,
    status: String,
    category: StatusCategory,
    /// When the status was read (epoch ms, this machine's clock).
    status_at: i64,
    /// A fingerprint of the description.
    description: String,
    /// The ids of the newest comments. Older ones are told by `updated`.
    seen: BTreeSet<String>,
}

impl Known {
    fn of(detail: &Detail) -> Self {
        Self {
            page: detail.summary.url.clone(),
            updated: detail.summary.updated.clone(),
            status: detail.summary.status.clone(),
            category: detail.summary.status_category,
            status_at: detail.read_at,
            description: detail.description_print(),
            seen: detail
                .comments
                .iter()
                .map(|r| r.comment.id.clone())
                .collect(),
        }
    }

    /// Take note of what this hub changed itself: not news, whatever else is.
    fn note_ours(&mut self, service: &Service, detail: &Detail) {
        let ours = detail.comments.iter().filter(|r| r.ours);
        self.seen.extend(ours.map(|r| r.comment.id.clone()));
        if self.moved_by_us(service, &detail.summary.status) {
            self.status = detail.summary.status.clone();
            self.category = detail.summary.status_category;
            self.status_at = detail.read_at;
        }
    }

    fn moved_by_us(&self, service: &Service, status: &str) -> bool {
        let change = Change::Status {
            name: status,
            since: self.status_at,
        };
        self.status != status && service.ledger.ours(&self.page, change)
    }
}

/// What a ticket's agent has not been told yet.
#[derive(Clone, Debug, Default, PartialEq)]
struct News {
    moved: Option<Moved>,
    /// The new description, and who wrote it where the tracker says.
    description: Option<(String, String)>,
    comments: Vec<Remark>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
struct Moved {
    from: String,
    to: String,
    #[serde(default)]
    by: String,
    /// The kind of event it is, by where it led.
    kind: MovedKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum MovedKind {
    /// Within the same group of statuses.
    #[default]
    StatusChanged,
    TicketDone,
    TicketReopened,
}

impl MovedKind {
    fn of(from: StatusCategory, to: StatusCategory) -> Self {
        match (from, to) {
            (from, to) if from == to => Self::StatusChanged,
            (_, StatusCategory::Done) => Self::TicketDone,
            (StatusCategory::Done, _) => Self::TicketReopened,
            _ => Self::StatusChanged,
        }
    }
}

impl News {
    /// What `detail` says that `known` does not.
    fn of(service: &Service, known: &Known, detail: &Detail) -> Self {
        let mut news = Self::default();
        let status = &detail.summary.status;
        if *status != known.status && !known.moved_by_us(service, status) {
            let last = detail.moved.as_ref().filter(|last| last.to == *status);
            // From where the agent believes it is, unless the user moved it
            // here first and somebody moved it on.
            let from = last
                .map(|last| last.from.as_str())
                .filter(|from| known.moved_by_us(service, from))
                .unwrap_or(&known.status);
            if from != status {
                news.moved = Some(Moved {
                    from: from.to_owned(),
                    to: status.clone(),
                    by: last.map(|last| last.by.clone()).unwrap_or_default(),
                    kind: MovedKind::of(known.category, detail.summary.status_category),
                });
            }
        }
        if known.description != detail.description_print() {
            let by = detail.described_by.clone().unwrap_or_default();
            news.description = Some((detail.description.clone(), by));
        }
        // Writing a comment moves `updated`, so one from well before that is
        // only unknown because newer ones pushed it out of what is kept.
        let before = changes::time(&known.updated).unwrap_or(0) - CLOCK_SLACK;
        news.comments = detail
            .comments
            .iter()
            .filter(|r| {
                !r.ours && (r.at == 0 || r.at >= before) && !known.seen.contains(&r.comment.id)
            })
            .cloned()
            .collect();
        news
    }

    fn count(&self) -> usize {
        usize::from(self.moved.is_some())
            + usize::from(self.description.is_some())
            + self.comments.len()
    }

    /// The agent's message. All of it but the titles' fixed words is other
    /// people's text, so it is quoted or flattened (`link_updates`).
    fn message(&self, key: &str, title: &str, url: &str) -> String {
        let by = |by: &str| match by.trim() {
            "" => String::new(),
            by => format!(" by {by}"),
        };
        let mut entries = Vec::new();
        if let Some(moved) = &self.moved {
            let kind = match moved.kind {
                MovedKind::StatusChanged => "status-changed",
                MovedKind::TicketDone => "ticket-done",
                MovedKind::TicketReopened => "ticket-reopened",
            };
            entries.push(link_updates::event(
                &format!(
                    "Status changed from {} to {}{}",
                    moved.from,
                    moved.to,
                    by(&moved.by)
                ),
                kind,
            ));
        }
        if let Some((text, author)) = &self.description {
            let mut entry = link_updates::event(
                &format!("Description changed{}", by(author)),
                "description-changed",
            );
            let mut text = text.trim().to_owned();
            if text.len() > DESCRIPTION_LIMIT {
                text.truncate(text.floor_char_boundary(DESCRIPTION_LIMIT));
                text.push_str("\n… (the rest is in the get_ticket tool)");
            }
            if text.is_empty() {
                text = "(empty now)".into();
            }
            entry.push_str(&link_updates::quote(&text));
            entries.push(entry);
        }
        for Remark { comment, .. } in &self.comments {
            entries.push(
                link_updates::event("New comment", "comment")
                    + &link_updates::comment(&comment.author, &comment.body),
            );
        }
        let subject = match title.trim() {
            "" => key.to_owned(),
            title => format!("{key} {}", title.chars().take(120).collect::<String>()),
        };
        let mut out = link_updates::header(TICKET, "updates", &subject, url, self.count());
        for entry in entries {
            out.push_str(&entry);
            if out.len() > MESSAGE_LIMIT {
                out.truncate(out.floor_char_boundary(MESSAGE_LIMIT));
                out.push_str("\n  … (more in the get_ticket tool)\n");
                break;
            }
        }
        out.push_str(&link_updates::tail(TICKET, &["information"]));
        out
    }
}

/// session → ticket key → what its agent knows.
type AllKnown = BTreeMap<String, BTreeMap<String, Known>>;

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    sessions: AllKnown,
}

/// [`AllKnown`] on disk.
struct Memory {
    path: Option<PathBuf>,
    state: Mutex<AllKnown>,
}

impl Memory {
    /// Unreadable is empty: every ticket's next read is its first.
    fn open(path: Option<PathBuf>) -> Self {
        let sessions = path
            .as_ref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| match serde_json::from_slice::<File>(&bytes) {
                Ok(file) => Some(file.sessions),
                Err(error) => {
                    eprintln!("the ticket watch record was unreadable and starts empty: {error}");
                    None
                }
            })
            .unwrap_or_default();
        Self {
            path,
            state: Mutex::new(sessions),
        }
    }

    /// A panic in the middle of a change left at worst an unwritten one.
    fn state(&self) -> MutexGuard<'_, AllKnown> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self, session: &str, key: &str) -> Option<Known> {
        self.state().get(session)?.get(key).cloned()
    }

    fn set(&self, session: &str, key: &str, known: Known) {
        self.update(|sessions| {
            sessions
                .entry(session.to_owned())
                .or_default()
                .insert(key.to_owned(), known);
        });
    }

    /// Keep what `watched` says, within [`MAX_KNOWN`] (the ones read longest
    /// ago go first).
    fn prune(&self, watched: impl Fn(&str) -> Vec<String>) {
        self.update(|sessions| {
            for (session, tickets) in sessions.iter_mut() {
                let watched = watched(session);
                tickets.retain(|key, _| watched.contains(key));
            }
            let mut ages: Vec<(i64, String, String)> = sessions
                .iter()
                .flat_map(|(session, tickets)| {
                    tickets
                        .iter()
                        .map(|(key, known)| (known.status_at, session.clone(), key.clone()))
                })
                .collect();
            ages.sort();
            let extra = ages.len().saturating_sub(MAX_KNOWN);
            for (_, session, key) in ages.into_iter().take(extra) {
                sessions.get_mut(&session).map(|t| t.remove(&key));
            }
            sessions.retain(|_, tickets| !tickets.is_empty());
        });
    }

    /// The change stands for this run even when it cannot be written.
    fn update(&self, change: impl FnOnce(&mut AllKnown)) {
        let mut state = self.state();
        let before = state.clone();
        change(&mut state);
        if *state == before {
            return;
        }
        let Some(path) = &self.path else { return };
        let file = File {
            sessions: state.clone(),
        };
        let written = serde_json::to_vec_pretty(&file)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| atomic_bytes(path, &bytes));
        if let Err(error) = written {
            tracing::warn!(%error, "the ticket watch record was not written");
        }
    }
}

/// The tickets of one tracker attached to sessions, watched.
pub(super) struct Tickets<'a> {
    on: TrackerId,
    sessions: &'a Sessions,
    service: Arc<Service>,
    references: Arc<SessionReferences>,
    known: Memory,
    /// When each ticket was last read.
    read: Timers<String>,
    /// How often in a row reading a ticket in full failed.
    failed: HashMap<String, u32>,
    /// Tickets that are finished, or not shown to us: read less often.
    settled: BTreeSet<String>,
    /// Nothing is asked before this: the tracker limits requests, or is not
    /// answering.
    not_before: Option<Instant>,
    /// How often in a row it could not be asked at all.
    outages: u32,
    /// The last full read of each ticket.
    details: HashMap<String, Arc<Detail>>,
    /// The tickets read in this pass.
    fresh: BTreeSet<String>,
}

/// `every`, doubled for each failure in a row.
fn after_failures(every: Duration, failures: u32) -> Duration {
    (every * 2u32.pow(failures.min(5))).min(LONGEST_WAIT.max(every))
}

impl<'a> Tickets<'a> {
    pub(super) fn new(
        on: TrackerId,
        sessions: &'a Sessions,
        service: Arc<Service>,
        references: Arc<SessionReferences>,
        record: Option<PathBuf>,
    ) -> Self {
        Self {
            on,
            sessions,
            service,
            references,
            known: Memory::open(record),
            read: Timers::default(),
            failed: HashMap::new(),
            settled: BTreeSet::new(),
            not_before: None,
            outages: 0,
            details: HashMap::new(),
            fresh: BTreeSet::new(),
        }
    }

    /// The tickets `session` is told about, from the store each time: a
    /// launch writes straight to it, and a ticket may be detached or muted
    /// at any moment.
    fn tickets(&self, session: &str, site: Option<&str>) -> Vec<String> {
        self.references
            .notifying(session)
            .into_iter()
            .filter_map(|(key, url)| self.service.watched(self.on, site, &key, url.as_deref()))
            .collect()
    }

    fn told_about(&self, session: &str, key: &str) -> bool {
        let site = self.service.site(self.on);
        self.service.notifies()
            && self
                .tickets(session, site.as_deref())
                .iter()
                .any(|k| k == key)
    }

    /// Read what is due, for the pass that follows.
    pub(super) async fn look(&mut self) {
        self.fresh.clear();
        let on = self.service.notifies();
        let site = self.service.site(self.on);
        let site = site.as_deref();
        // Forgetting a muted, detached or deleted one also means that what
        // happens until it is back is not news then.
        self.known.prune(|session| {
            if on {
                self.tickets(session, site)
            } else {
                vec![]
            }
        });
        let mut watching: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if on {
            for session in self.sessions.live() {
                for key in self.tickets(&session, site) {
                    watching.entry(key).or_default().push(session.clone());
                }
            }
        }
        self.read.retain(|key, _| watching.contains_key(key));
        self.details.retain(|key, _| watching.contains_key(key));
        self.failed.retain(|key, _| watching.contains_key(key));
        self.settled.retain(|key| watching.contains_key(key));
        if watching.is_empty() || self.not_before.is_some_and(|at| Instant::now() < at) {
            return;
        }
        let pace = match self.service.through_acli(self.on).await {
            Ok(true) => ACLI_EVERY,
            Ok(false) => READ_EVERY,
            // Not set up: look again when it may be.
            Err(_) => return self.wait(READ_EVERY),
        };
        let every = |key: &String| match self.failed.get(key) {
            Some(failures) => after_failures(pace, *failures),
            None if self.settled.contains(key) => SETTLED_EVERY,
            None => pace,
        };
        if !watching.keys().any(|key| self.read.due(key, every(key))) {
            return;
        }
        // One search answers for all: those due soon come along.
        let due: Vec<String> = watching
            .keys()
            .filter(|key| self.read.due(key, every(key) / 2))
            .cloned()
            .collect();
        let mut in_full = 0;
        for batch in due.chunks(BATCH) {
            let rows = self.service.rows(self.on, batch).await;
            for key in rows.missing {
                self.settled.insert(key.clone());
                self.read.mark(key);
            }
            for (key, row) in rows.found {
                let known: Vec<Option<Known>> = watching[&key]
                    .iter()
                    .map(|session| self.known.get(session, &key))
                    .collect();
                let current = |known: &Option<Known>| {
                    known
                        .as_ref()
                        .is_some_and(|k| k.updated == row.updated && k.page == row.url)
                };
                if known.iter().all(current) {
                    // Done, and every agent knows.
                    if row.status_category == StatusCategory::Done {
                        self.settled.insert(key.clone());
                    } else {
                        self.settled.remove(&key);
                    }
                    self.failed.remove(&key);
                    self.read.mark(key);
                    continue;
                }
                self.settled.remove(&key);
                let read = self
                    .details
                    .get(&key)
                    .is_some_and(|d| d.summary.updated == row.updated);
                if !read {
                    if in_full == DETAILS_PER_PASS {
                        // Not marked as read: due again in the next pass.
                        continue;
                    }
                    in_full += 1;
                    match self.service.detail(&row.key).await {
                        Ok(detail) => {
                            self.details.insert(key.clone(), Arc::new(detail));
                        }
                        Err(error) => {
                            if let Some(wait) = changes::throttled(&error) {
                                return self.limited(wait);
                            }
                            tracing::debug!(%key, %error, "ticket not read");
                            *self.failed.entry(key.clone()).or_default() += 1;
                            self.read.mark(key);
                            continue;
                        }
                    }
                }
                self.failed.remove(&key);
                self.read.mark(key.clone());
                self.fresh.insert(key);
            }
            if let Some(error) = rows.stopped {
                if let Some(wait) = changes::throttled(&error) {
                    return self.limited(wait);
                }
                tracing::debug!(%error, "tickets not read");
                self.outages += 1;
                return self.wait(after_failures(pace, self.outages));
            }
        }
        self.outages = 0;
    }

    fn wait(&mut self, wait: Duration) {
        self.not_before = Some(Instant::now() + wait);
    }

    /// The tracker limits this account's requests: wait as long as it said, and
    /// longer each time when it did not.
    fn limited(&mut self, wait: Option<Duration>) {
        self.outages += 1;
        let ours = after_failures(READ_EVERY, self.outages);
        // A broken header must not stop the watch for good.
        let longest = Duration::from_secs(24 * 60 * 60);
        self.wait(wait.map_or(ours, |wait| wait.min(longest)));
    }
}

impl Adapter for Tickets<'_> {
    const NAME: &'static str = "ticket";
    type Snapshot = Arc<Detail>;

    fn watched(&self, live: &[String]) -> Vec<Watched> {
        if self.fresh.is_empty() {
            return vec![];
        }
        let site = self.service.site(self.on);
        live.iter()
            .flat_map(|session| {
                self.tickets(session, site.as_deref())
                    .into_iter()
                    .filter(|key| self.fresh.contains(key))
                    .map(|key| Watched {
                        session: session.clone(),
                        subject: key,
                        // `look` paces the reading.
                        every: Duration::ZERO,
                    })
            })
            .collect()
    }

    async fn fetch(&self, subject: &str) -> Result<Arc<Detail>> {
        self.details
            .get(subject)
            .cloned()
            .ok_or_else(|| anyhow!("{subject} was not read"))
    }

    async fn observe(&self, session: &str, subject: &str, detail: &Arc<Detail>) {
        if !self.told_about(session, subject) {
            return;
        }
        let known = match self.known.get(session, subject) {
            Some(mut known) if known.page == detail.summary.url => {
                known.note_ours(&self.service, detail);
                if News::of(&self.service, &known, detail).count() == 0 {
                    Known::of(detail)
                } else {
                    known
                }
            }
            // What is there at the first read is not news.
            _ => Known::of(detail),
        };
        self.known.set(session, subject, known);
    }

    fn news(&self, session: &str, subject: &str, detail: &Arc<Detail>) -> Option<String> {
        if !self.told_about(session, subject) {
            return None;
        }
        let known = self.known.get(session, subject)?;
        let news = News::of(&self.service, &known, detail);
        let ticket = &detail.summary;
        (news.count() > 0).then(|| news.message(&ticket.key, &ticket.title, &ticket.url))
    }

    fn delivered(&self, session: &str, subject: &str, detail: &Arc<Detail>) {
        // Detached or muted while it was sent: nothing to remember.
        if self.told_about(session, subject) {
            self.known.set(session, subject, Known::of(detail));
        }
    }
}

#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests;
