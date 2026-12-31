//! Which pull request each session is linked to, persisted in
//! `<config>/pr-links.json` and keyed by session id, so adopted and external
//! sessions can be linked as well as the ones Workspacer launched.
//!
//! An explicit unlink is remembered (a link with no `url`): automatic linking
//! by branch or by the agent never overrides a choice the user made. A
//! session deleted for good (`sessions.forget`) takes its entry with it.
//!
//! The document also keeps the ids of comments this hub posted, so its own
//! replies are not news to an agent after a restart.
use super::{
    model::{Checks, PullRequest, State, Threads},
    remote::{self, Kind, PrRef},
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Mutex, MutexGuard, PoisonError},
};

/// Posted comment ids kept, newest last. The watch also marks each one seen
/// as it reads it, so an id only has to outlive the next read.
const MAX_POSTED: usize = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Source {
    /// Linked or unlinked by a person.
    User,
    /// The session's branch has this pull request open.
    Branch,
    /// The agent opened (or named) it.
    Agent,
}

impl Source {
    pub(crate) fn from_wire(value: &str) -> Option<Self> {
        match value {
            "user" => Some(Self::User),
            "branch" => Some(Self::Branch),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }
}

/// What the session is to its pull request. Links from hubs before reviews
/// were theirs to say are authors'.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role {
    /// It works on it: comments, reviews and CI are its to act on.
    #[default]
    Author,
    /// It reviews somebody else's: only what changes the code under review,
    /// or ends it, concerns it.
    Review,
}

impl Role {
    fn is_author(&self) -> bool {
        *self == Self::Author
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Link {
    /// None: the user unlinked it, and automatic linking stays off.
    #[serde(default)]
    pub url: Option<String>,
    pub source: Source,
    #[serde(default, skip_serializing_if = "Role::is_author")]
    pub role: Role,
    pub linked_at: i64,
    /// The pull request was made after its session began: nothing on it is
    /// older than the session, so its first read is news too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub during_session: bool,
    /// The last details read from the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<PullRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unresolved: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<i64>,
    /// Comments the agent has already been told about, by
    /// `PrRef::comment_key`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub seen: BTreeSet<String>,
    /// When its pull request was merged (Unix milliseconds), while the
    /// session has yet to move to Done for it (see `sessions::finishing`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged: Option<i64>,
    /// The rest of what the agent has already been told.
    #[serde(default, skip_serializing_if = "Told::is_empty")]
    pub told: Told,
}

/// What an agent knows of its pull request besides the comments. A part is
/// `None` until it has been read once (new links, and links from hubs
/// through 0.171.0): what that first read finds is where news starts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Told {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<State>,
    /// Submitted reviews, by id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviews: Option<BTreeSet<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ci: Option<ToldCi>,
    /// Whether it conflicted with its target branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflicts: Option<bool>,
    /// The head commit a reviewing session knows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ToldCi {
    /// The last commit whose failed run is old news.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
    /// The agent heard of a failure and not yet of a passing run.
    pub broken: bool,
    /// A failed check of `failed` was run again from here. These are the runs
    /// that had failed by then: once others have, that run has ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rerun: Option<BTreeSet<String>>,
}

impl ToldCi {
    /// Whether these failures are news.
    pub(crate) fn news(&self, checks: &Checks) -> bool {
        // One that passed this time is gone; one that failed again has
        // another id, or another run of it. Either way the run ended.
        let again = |known: &BTreeSet<String>| {
            let failing = checks.failing.iter().filter_map(super::model::Check::ran);
            failing.collect::<BTreeSet<String>>() != *known
        };
        self.failed.as_deref() != Some(&checks.commit) || self.rerun.as_ref().is_some_and(again)
    }
}

impl Told {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl Link {
    pub(crate) fn new(url: String, source: Source, pull_request: Option<PullRequest>) -> Self {
        Self {
            url: Some(url),
            source,
            role: Role::Author,
            linked_at: chrono::Utc::now().timestamp_millis(),
            during_session: false,
            pull_request: pull_request.map(|pr| pr.brief()),
            unresolved: None,
            checked_at: None,
            seen: BTreeSet::new(),
            merged: None,
            told: Told::default(),
        }
    }

    /// The link of a session that reviews `commit` of the pull request.
    pub(crate) fn review(url: String, source: Source, details: PullRequest, commit: &str) -> Self {
        let told = Told {
            state: Some(details.state),
            head: Some(commit.to_owned()),
            ..Default::default()
        };
        Self {
            role: Role::Review,
            told,
            ..Self::new(url, source, Some(details))
        }
    }

    /// Make everything on the pull request news, when it was `created` after
    /// its session `began` (Unix milliseconds). Only before its first read,
    /// and never for a reviewer.
    pub(crate) fn expect_news(&mut self, created: Option<&str>, began: Option<i64>) {
        let created = created
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.timestamp_millis());
        if self.role == Role::Review
            || self.checked_at.is_some()
            || self.told != Told::default()
            || !matches!((created, began), (Some(created), Some(began)) if created >= began)
        {
            return;
        }
        self.during_session = true;
        self.told = Told {
            state: Some(State::Open),
            reviews: Some(BTreeSet::new()),
            ci: Some(ToldCi::default()),
            conflicts: Some(false),
            head: None,
        };
    }

    /// Keep what was read of the pull request, and that it was merged since
    /// it was last read. One already merged when it was linked is old news.
    pub(crate) fn read(&mut self, details: &PullRequest) {
        let open = match &self.pull_request {
            Some(_) => !self.ended(),
            None => self.during_session,
        };
        if details.state != State::Merged {
            self.merged = None;
        } else if open && self.role == Role::Author {
            let now = chrono::Utc::now().timestamp_millis();
            let at = details
                .merged_at
                .as_deref()
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok());
            self.merged = Some(at.map_or(now, |at| at.timestamp_millis().min(now)));
        }
        self.pull_request = Some(details.brief());
    }

    /// The pull request was merged or closed, as last read.
    pub(crate) fn ended(&self) -> bool {
        let state = self.pull_request.as_ref().map(|pr| pr.state);
        matches!(state, Some(State::Merged | State::Closed))
    }

    pub(crate) fn unlinked() -> Self {
        Self {
            url: None,
            source: Source::User,
            role: Role::Author,
            linked_at: chrono::Utc::now().timestamp_millis(),
            during_session: false,
            pull_request: None,
            unresolved: None,
            checked_at: None,
            seen: BTreeSet::new(),
            merged: None,
            told: Told::default(),
        }
    }

    /// Through 0.171.0 an Azure DevOps comment was recorded by its bare id,
    /// which every thread reuses. Reads such a set as it was read then (any
    /// thread's comment of that id was seen) and names the comments it meant.
    pub(crate) fn upgrade_seen(&mut self, pr: &PrRef, threads: &Threads) {
        if pr.repo.kind != Kind::AzureDevops || self.seen.iter().all(|key| key.contains('/')) {
            return;
        }
        let (keys, bare) = std::mem::take(&mut self.seen)
            .into_iter()
            .partition::<BTreeSet<_>, _>(|key| key.contains('/'));
        self.seen = keys;
        self.seen.extend(
            threads
                .comments()
                .filter(|(_, id)| bare.contains(*id))
                .map(|(thread, id)| pr.comment_key(thread, id)),
        );
    }

    /// The snapshot's `pullRequest` field.
    pub(crate) fn wire(&self) -> Option<Value> {
        let url = self.url.as_ref()?;
        let mut value = json!({"url": url, "source": self.source});
        if self.role == Role::Review {
            value["role"] = json!(self.role);
        }
        if self.during_session {
            value["duringSession"] = json!(true);
        }
        if let Some(pr) = &self.pull_request {
            value["provider"] = json!(pr.provider);
            value["repo"] = json!(pr.repo);
            value["number"] = json!(pr.number);
            value["title"] = json!(pr.title);
            value["state"] = json!(pr.state);
            value["sourceBranch"] = json!(pr.source_branch);
            value["targetBranch"] = json!(pr.target_branch);
            value["author"] = json!(pr.author);
            if let Some(decision) = pr.review_decision {
                value["reviewDecision"] = json!(decision);
            }
            if let Some(checks) = &pr.checks {
                value["checks"] = json!(checks);
            }
            if let Some(mergeable) = pr.mergeable {
                value["mergeable"] = json!(mergeable);
            }
        } else if let Some(parsed) = linked(url) {
            value["provider"] = json!(parsed.repo.kind);
            value["repo"] = json!(parsed.repo.display());
            value["number"] = json!(parsed.number);
        }
        if let Some(unresolved) = self.unresolved {
            value["unresolved"] = json!(unresolved);
        }
        Some(value)
    }
}

/// The pull request a stored link names. Its URL was accepted when it was
/// linked, with the provider known, so a host nobody recognises is a GitHub
/// Enterprise server's, unless the address has another provider's shape.
pub(crate) fn linked(url: &str) -> Option<PrRef> {
    remote::parse_pull_request(url, Some(Kind::Github))
}

#[derive(Clone, Default, PartialEq)]
struct File {
    sessions: BTreeMap<String, Link>,
    /// Entries this build cannot read, such as a link to a pull request on a
    /// provider a newer one added: as they were, so that build still has them.
    unread: BTreeMap<String, Value>,
    /// Comments this hub posted, by `PrRef::global_comment_key`.
    posted: Vec<String>,
}

/// [`File`] as it is stored: one bad entry must not lose the others.
#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    sessions: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    posted: Vec<String>,
}

impl From<Stored> for File {
    fn from(stored: Stored) -> Self {
        let mut file = Self {
            posted: stored.posted,
            ..Self::default()
        };
        for (session, value) in stored.sessions {
            match Link::deserialize(&value) {
                Ok(link) => {
                    file.sessions.insert(session, link);
                }
                Err(error) => {
                    eprintln!("a pull request link was unreadable and is left alone: {error}");
                    file.unread.insert(session, value);
                }
            }
        }
        file
    }
}

impl File {
    fn stored(&self) -> Result<Stored> {
        let mut sessions = self.unread.clone();
        for (session, link) in &self.sessions {
            sessions.insert(session.clone(), serde_json::to_value(link)?);
        }
        Ok(Stored {
            sessions,
            posted: self.posted.clone(),
        })
    }
}

pub(crate) struct Links {
    path: Option<PathBuf>,
    state: Mutex<File>,
}

impl Links {
    pub(crate) fn open(path: PathBuf) -> Self {
        let state = std::fs::read(&path)
            .ok()
            .and_then(|bytes| match serde_json::from_slice::<Stored>(&bytes) {
                Ok(stored) => Some(File::from(stored)),
                Err(error) => {
                    eprintln!("pull request links were unreadable and start empty: {error}");
                    None
                }
            })
            .unwrap_or_default();
        Self {
            path: Some(path),
            state: Mutex::new(state),
        }
    }

    #[cfg(test)]
    pub(crate) fn memory() -> Self {
        Self {
            path: None,
            state: Default::default(),
        }
    }

    /// A change is made on a copy and stored last, so what a panic in one
    /// leaves behind is the state before it: safe to go on with.
    fn state(&self) -> MutexGuard<'_, File> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn get(&self, session: &str) -> Option<Link> {
        self.state().sessions.get(session).cloned()
    }

    /// The sessions linked to the pull request at `url` as its author, and
    /// whether somebody said so: a link made because of the branch only means
    /// that the session's folder is on it.
    pub(crate) fn authors(&self, url: &str) -> Vec<(String, bool)> {
        let state = self.state();
        let linked = state.sessions.iter().filter(|(_, link)| {
            link.role == Role::Author
                && link
                    .url
                    .as_deref()
                    .is_some_and(|own| own.eq_ignore_ascii_case(url))
        });
        linked
            .map(|(session, link)| (session.clone(), link.source != Source::Branch))
            .collect()
    }

    /// The sessions linked to a pull request that was still open when last
    /// read, and since `since` (Unix milliseconds).
    pub(crate) fn unfinished(&self, since: i64) -> Vec<(String, String)> {
        let state = self.state();
        let open = state.sessions.iter().filter(|(_, link)| {
            link.role == Role::Author && link.linked_at >= since && !link.ended()
        });
        open.filter_map(|(session, link)| Some((session.clone(), link.url.clone()?)))
            .collect()
    }

    /// The sessions still to move to Done for their merged pull request, and
    /// when it was merged.
    pub(crate) fn merged(&self) -> Vec<(String, i64)> {
        let state = self.state();
        let merged = state.sessions.iter();
        merged
            .filter_map(|(session, link)| Some((session.clone(), link.merged?)))
            .collect()
    }

    /// Any of `sessions` works on a pull request that has not ended.
    pub(crate) fn any_open(&self, sessions: &[String]) -> bool {
        let state = self.state();
        sessions.iter().any(|session| {
            state.sessions.get(session).is_some_and(|link| {
                link.url.is_some() && link.role == Role::Author && !link.ended()
            })
        })
    }

    pub(crate) fn set(&self, session: &str, link: Link) -> Result<()> {
        self.update(false, |state| {
            state.sessions.insert(session.to_owned(), link);
            state.unread.remove(session);
        })
    }

    /// Record what the watch learned about a link; a no-op when the session
    /// has none. It holds for this run even when it cannot be written, so a
    /// full disk does not make the agent hear the same comments again.
    pub(crate) fn modify(&self, session: &str, change: impl FnOnce(&mut Link)) -> Result<()> {
        self.update(true, |state| {
            if let Some(link) = state.sessions.get_mut(session) {
                change(link);
            }
        })
    }

    /// Drop the entry (a link or an unlink) of a session deleted for good.
    /// Whether there was one.
    pub(crate) fn forget(&self, session: &str) -> Result<bool> {
        if self.get(session).is_none() && !self.state().unread.contains_key(session) {
            return Ok(false);
        }
        self.update(false, |state| {
            state.sessions.remove(session);
            state.unread.remove(session);
        })?;
        Ok(true)
    }

    /// `to` continues `from`: the link, or the user's unlink, and what its
    /// agent was told so far go along.
    pub(crate) fn hand_over(&self, from: &str, to: &str) -> Result<()> {
        if self.get(from).is_none() && !self.state().unread.contains_key(from) {
            return Ok(());
        }
        self.update(false, |state| {
            if let Some(link) = state.sessions.remove(from) {
                state.sessions.insert(to.to_owned(), link);
            }
            if let Some(link) = state.unread.remove(from) {
                state.unread.insert(to.to_owned(), link);
            }
        })
    }

    /// Keep newer details for every session linked to `pr`; the sessions
    /// whose row that changes. What their agents were told stays as it is.
    pub(crate) fn refresh(&self, pr: &PrRef, details: &PullRequest) -> Result<Vec<String>> {
        let url = pr.url();
        let brief = Some(details.brief());
        let mut changed = Vec::new();
        let written = self.update(true, |state| {
            for (session, link) in &mut state.sessions {
                let same = |linked: &str| {
                    linked.eq_ignore_ascii_case(&url) || linked.eq_ignore_ascii_case(&details.url)
                };
                if link.url.as_deref().is_some_and(same) && link.pull_request != brief {
                    link.read(details);
                    changed.push(session.clone());
                }
            }
        });
        written.map(|()| changed)
    }

    /// A failed check of `commit` runs again: how it ends is news to the
    /// sessions that work on `pr`, although the commit is the same.
    pub(crate) fn expect_rerun(
        &self,
        pr: &PrRef,
        commit: &str,
        failing: BTreeSet<String>,
    ) -> Result<()> {
        let url = pr.url();
        self.update(true, |state| {
            for link in state.sessions.values_mut() {
                let same = |linked: &str| linked.eq_ignore_ascii_case(&url);
                if link.role == Role::Author && link.url.as_deref().is_some_and(same) {
                    let ci = link.told.ci.get_or_insert_default();
                    ci.failed = Some(commit.to_owned());
                    ci.broken = true;
                    ci.rerun = Some(failing.clone());
                }
            }
        })
    }

    /// Whether an author's session linked to `url` that `ready` accepts has
    /// not heard of the failures in `checks`.
    pub(crate) fn unheard(&self, url: &str, checks: &Checks, ready: impl Fn(&str) -> bool) -> bool {
        let state = self.state();
        let waiting = |link: &Link| {
            link.role == Role::Author
                && link.url.as_deref() == Some(url)
                && link.told.ci.as_ref().is_none_or(|ci| ci.news(checks))
        };
        let sessions: Vec<String> = state
            .sessions
            .iter()
            .filter(|(_, link)| waiting(link))
            .map(|(session, _)| session.clone())
            .collect();
        // Not while the links are locked: `ready` reads other state.
        drop(state);
        sessions.iter().any(|session| ready(session))
    }

    pub(crate) fn posted(&self, key: &str) -> bool {
        self.state().posted.iter().any(|posted| posted == key)
    }

    /// Remember a comment this hub posted, for this run even when it cannot
    /// be written.
    pub(crate) fn remember_posted(&self, key: String) -> Result<()> {
        self.update(true, |state| {
            if !state.posted.contains(&key) {
                state.posted.push(key);
                let extra = state.posted.len().saturating_sub(MAX_POSTED);
                state.posted.drain(..extra);
            }
        })
    }

    /// `keep`: the change stands for this run even if writing it fails.
    fn update(&self, keep: bool, change: impl FnOnce(&mut File)) -> Result<()> {
        let mut state = self.state();
        let mut next = state.clone();
        change(&mut next);
        if next == *state {
            return Ok(());
        }
        let written = match &self.path {
            Some(path) => serde_json::to_vec_pretty(&next.stored()?)
                .map_err(Into::into)
                .and_then(|bytes| crate::services::shell::config::atomic_bytes(path, &bytes)),
            None => Ok(()),
        };
        if written.is_ok() || keep {
            *state = next;
        }
        written
    }

    /// Adds `pullRequest` to a session snapshot that has a link.
    pub(crate) fn enrich(&self, mut row: Value) -> Value {
        let Some(id) = crate::services::sessions::row::SessionRow::new(&row).id_wire() else {
            return row;
        };
        let wire = self.state().sessions.get(id).and_then(Link::wire);
        if let (Some(wire), Some(object)) = (wire, row.as_object_mut()) {
            object.insert("pullRequest".into(), wire);
        }
        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_persist_and_an_unlink_is_remembered_but_not_shown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pr-links.json");
        let links = Links::open(path.clone());
        links
            .set(
                "a",
                Link::new("https://github.com/o/r/pull/5".into(), Source::Agent, None),
            )
            .unwrap();
        links.set("b", Link::unlinked()).unwrap();
        let reopened = Links::open(path);
        let a = reopened.enrich(json!({"sessionId": "a"}));
        assert_eq!(a["pullRequest"]["number"], 5);
        assert_eq!(a["pullRequest"]["repo"], "o/r");
        assert_eq!(a["pullRequest"]["source"], "agent");
        let b = reopened.enrich(json!({"sessionId": "b"}));
        assert!(b.get("pullRequest").is_none());
        assert_eq!(reopened.get("b").unwrap().source, Source::User);
    }

    #[test]
    fn an_enterprise_link_keeps_its_provider() {
        let url = "https://git.example.com/team/app/pull/5";
        assert_eq!(remote::parse_pull_request(url, None), None);
        assert_eq!(linked(url).unwrap().repo.host, "git.example.com");
        let links = Links::memory();
        links
            .set("a", Link::new(url.into(), Source::User, None))
            .unwrap();
        let row = links.enrich(json!({"sessionId": "a"}));
        assert_eq!(row["pullRequest"]["provider"], "github");
        assert_eq!(row["pullRequest"]["repo"], "team/app");
    }

    #[test]
    fn forgetting_a_session_drops_its_entry_and_only_its_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pr-links.json");
        let links = Links::open(path.clone());
        links.set("gone", Link::unlinked()).unwrap();
        links.set("live", Link::unlinked()).unwrap();
        links.forget("gone").unwrap();
        links.forget("never-linked").unwrap();
        let reopened = Links::open(path);
        assert!(reopened.get("gone").is_none());
        assert!(reopened.get("live").is_some_and(|l| l.url.is_none()));
    }

    #[test]
    fn posted_comments_persist_up_to_a_bound() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pr-links.json");
        let links = Links::open(path.clone());
        links.state().posted = (0..MAX_POSTED).map(|n| format!("c{n}")).collect();
        links.remember_posted("mine".into()).unwrap();
        links.remember_posted("mine".into()).unwrap();
        let reopened = Links::open(path);
        assert_eq!(reopened.state().posted.len(), MAX_POSTED);
        assert!(reopened.posted("mine") && reopened.posted("c1"));
        assert!(!reopened.posted("c0"), "the oldest goes first");
    }

    #[test]
    fn an_entry_of_an_unknown_provider_does_not_lose_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pr-links.json");
        let strange = json!({"url": "https://forge.test/o/r/pulls/1", "source": "user",
            "linkedAt": 1, "pullRequest": {"provider": "sourcehut"}});
        let stored = json!({"posted": ["c1"], "sessions": {
            "old": {"url": null, "source": "user", "linkedAt": 1}, "new": strange}});
        std::fs::write(&path, stored.to_string()).unwrap();
        let links = Links::open(path.clone());
        assert!(links.get("old").is_some() && links.get("new").is_none());
        assert!(links.posted("c1"));
        // Writing keeps what could not be read, until it is replaced.
        let read = || serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap();
        links.set("third", Link::unlinked()).unwrap();
        assert_eq!(read()["sessions"]["new"], strange);
        links.set("new", Link::unlinked()).unwrap();
        assert!(links.forget("new").is_ok());
        assert_eq!(read()["sessions"].get("new"), None);
    }

    #[test]
    fn what_the_watch_recorded_holds_when_it_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the directory should be: every write fails.
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, "").unwrap();
        let links = Links::open(blocked.join("pr-links.json"));
        assert!(links.remember_posted("mine".into()).is_err());
        assert!(links.posted("mine"));
        links.state().sessions.insert("a".into(), Link::unlinked());
        let seen = links.modify("a", |link| {
            link.seen.insert("C1".into());
        });
        assert!(seen.is_err());
        assert!(links.get("a").unwrap().seen.contains("C1"));
        // A person's choice is refused instead: they are told it failed.
        assert!(links.set("b", Link::unlinked()).is_err());
        assert!(links.get("b").is_none());
    }

    #[test]
    fn a_panic_while_changing_a_link_does_not_break_the_others() {
        let links = Links::memory();
        links.set("a", Link::unlinked()).unwrap();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            links.modify("a", |_| panic!("bad link"))
        }));
        assert!(panicked.is_err());
        assert!(links.get("a").is_some());
        assert_eq!(links.enrich(json!({"sessionId": "a"}))["sessionId"], "a");
    }
}
