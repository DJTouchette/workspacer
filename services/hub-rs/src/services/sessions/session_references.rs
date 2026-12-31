//! What a session is about: the tickets, pull requests and links attached to
//! it. A session may carry several of each.
//!
//! An attachment is a concrete record, not text in a prompt: native attaches
//! a ticket when it is sent to an agent or picked from the `#` menu, a launch
//! brings the ones it starts with (`launch.spawn {references}`), a person
//! adds or removes one in Session details, and an agent attaches its own work
//! through the MCP tool `attach_reference`. Every session snapshot carries the
//! list as `references`, and `sessions.search` finds a session by them.
//!
//! The session's single *linked* pull request (`sessions.linkPullRequest`,
//! the one the hub watches for reviews and merges) is separate; attaching a
//! pull request to a session with no link also links it.
//!
//! Rules:
//! - Identity is `(kind, key)`, case-insensitive: attaching the same ticket
//!   again updates its URL or title instead of adding a second one.
//! - An agent may attach and remove what agents attached, but never removes
//!   or rewrites what a person attached.
//! - An agent hears what changes on a ticket the hub follows (`service::ticket_watch`)
//!   when the user attached it, unless the user muted it; on one an agent
//!   attached, only once the user asked for it (`sessions.setReferenceNotify`).
//!   At most [`MAX_NOTIFYING`] tickets of a session report, the first ones.
//!   What clients read says which as `updates` ([`Updates`]).
//!
//! The document is `<data>/session-references.json`,
//! `{sessions: {sessionId: [reference…]}}`.
use crate::services::workspace::{pull_requests::remote, tickets};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Mutex, OnceLock},
};
use workspacer_kernel::search_text::Words;

/// References one session may carry.
pub const MAX_PER_SESSION: usize = 50;
/// References one launch may bring along.
pub const MAX_PER_LAUNCH: usize = 10;
/// Tickets of one session whose changes its agent is told.
pub const MAX_NOTIFYING: usize = 5;
/// Sessions the document keeps; past it the least recently touched go first.
pub const MAX_SESSIONS: usize = 5_000;
const MAX_KEY_CHARS: usize = 200;
const MAX_TITLE_CHARS: usize = 300;
const MAX_ID_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Ticket,
    PullRequest,
    Link,
}

impl Kind {
    pub fn from_wire(wire: &str) -> Option<Self> {
        Some(match wire {
            "ticket" | "issue" => Self::Ticket,
            "pullRequest" | "pull_request" | "pr" => Self::PullRequest,
            "link" => Self::Link,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    User,
    Agent,
}

impl Source {
    pub fn from_wire(wire: Option<&str>) -> Result<Self> {
        match wire {
            None | Some("user") => Ok(Self::User),
            Some("agent") => Ok(Self::Agent),
            Some(_) => bail!("source must be 'user' or 'agent'"),
        }
    }
}

/// One attachment, in the wire shape clients read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reference {
    pub kind: Kind,
    /// How it is written: `PROJ-7`, `#12`, `owner/repo#12`, or a link's URL.
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub source: Source,
    /// Epoch milliseconds.
    pub added_at: i64,
    /// Whether the agent is told what changes on this ticket. `None`: as
    /// `source` says (the user's are told, an agent's are not).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<bool>,
}

/// Whether a ticket's changes reach the session's agent, as clients show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Updates {
    On,
    Muted,
    /// Wanted, but the session already has [`MAX_NOTIFYING`] that report.
    Limit,
}

/// For each ticket (its key and web address), whether its changes are read.
pub type Follows = Box<dyn Fn(&[(String, Option<String>)]) -> Vec<bool> + Send + Sync>;

impl Reference {
    /// The ticket this names, as its tracker spells it, when it may be on one
    /// whose changes are read: Jira, GitHub, or a GitLab or Gitea server. Which site
    /// it is on, and whether that is one the user set up, is for
    /// [`SessionReferences::follow`] and the watch to check.
    pub fn watched_key(&self) -> Option<String> {
        if self.kind != Kind::Ticket {
            return None;
        }
        let url = match self.url.as_deref().map(url::Url::parse) {
            None => return tickets::jira::key(&self.key).ok(),
            Some(url) => url.ok()?,
        };
        let host = url.host_str().unwrap_or_default();
        // A key alone may be any tracker's, so the address must be Jira's.
        if url.path().contains("/browse/")
            || host.ends_with(".atlassian.net")
            || host.ends_with(".jira.com")
        {
            return tickets::jira::key(&self.key).ok();
        }
        // An issue's page: the key may be written shorter (`#12`).
        ticket_key(&url)
            .filter(|key| key.contains('/'))
            .and_then(|key| tickets::tracker::key(&key).ok())
    }

    fn notifies(&self) -> bool {
        self.notify.unwrap_or(self.source == Source::User)
    }

    /// Attached by a caller that says it is the user but is not known to be
    /// (a session's token can say so too): only the user turns updates on.
    pub fn unconfirmed(mut self) -> Self {
        self.notify = Some(false);
        self
    }

    fn same(&self, kind: Kind, key: &str) -> bool {
        self.kind == kind && self.key.eq_ignore_ascii_case(key)
    }

    /// Whether its key, title and URL hold every one of `words` between them.
    pub fn matches(&self, words: &Words) -> bool {
        let own = [Some(&self.key), self.title.as_ref(), self.url.as_ref()];
        let own: Vec<&str> = own.into_iter().flatten().map(String::as_str).collect();
        words.all_in(&own.join("\n").to_lowercase())
    }

    /// One line describing it: `PROJ-7 · Fix login`.
    pub fn line(&self) -> String {
        match &self.title {
            Some(title) => format!("{} · {title}", self.key),
            None => self.key.clone(),
        }
    }
}

/// What a caller asks to attach, before it is checked.
#[derive(Default)]
pub struct Draft {
    pub kind: Option<String>,
    pub key: Option<String>,
    pub url: Option<String>,
    pub title: Option<String>,
}

fn text(value: Option<String>, max: usize, name: &str) -> Result<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.is_empty() {
        return Ok(None);
    }
    if value.chars().count() > max {
        bail!("{name} must be at most {max} characters");
    }
    Ok(Some(value))
}

/// An http(s) URL without credentials, as a link may be opened.
fn web_url(text: &str) -> Result<String> {
    let url = url::Url::parse(text).map_err(|_| anyhow::anyhow!("url must be an http(s) URL"))?;
    if !["http", "https"].contains(&url.scheme())
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("only http(s) URLs without credentials can be attached");
    }
    Ok(url.to_string())
}

/// Whether `key` is written like a ticket: `#12`, `PROJ-7`, `owner/repo#12`.
fn ticket_like(key: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if let Some((before, number)) = key.rsplit_once('#') {
        return digits(number) && !before.contains(char::is_whitespace);
    }
    key.rsplit_once('-').is_some_and(|(project, number)| {
        digits(number)
            && project.starts_with(|c: char| c.is_ascii_alphabetic())
            && project
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// A ticket's key read from its URL: Jira `/browse/PROJ-7`, Linear
/// `/issue/ENG-12/…`, GitHub or GitLab `/owner/repo/issues/12`.
fn ticket_key(url: &url::Url) -> Option<String> {
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    for (at, segment) in segments.iter().enumerate() {
        let next = segments.get(at + 1);
        match *segment {
            "browse" | "issue" | "selectedIssue" => {
                if let Some(next) = next.filter(|k| ticket_like(k)) {
                    return Some(next.to_uppercase());
                }
            }
            "issues" | "work_items" => {
                let number = next.filter(|n| n.bytes().all(|b| b.is_ascii_digit()))?;
                let repo: Vec<&str> = segments[..at]
                    .iter()
                    .copied()
                    .filter(|s| *s != "-")
                    .collect();
                return Some(match repo.len() {
                    0 => format!("#{number}"),
                    _ => format!("{}#{number}", repo.join("/")),
                });
            }
            _ => {}
        }
    }
    None
}

/// Check and complete a draft: the kind is inferred when absent, and a key is
/// derived from the URL when absent.
pub fn admit(draft: Draft, source: Source, now: i64) -> Result<Reference> {
    let url = match text(draft.url, 2048, "url")? {
        Some(url) => Some(web_url(&url)?),
        None => None,
    };
    let key = text(draft.key, MAX_KEY_CHARS, "key")?;
    let title = text(draft.title, MAX_TITLE_CHARS, "title")?;
    let parsed = url.as_deref().and_then(|u| url::Url::parse(u).ok());
    let pull_request = url
        .as_deref()
        .and_then(|u| remote::parse_pull_request(u, None));
    let kind = match draft.kind.as_deref().map(str::trim) {
        Some(wire) if !wire.is_empty() => Kind::from_wire(wire)
            .ok_or_else(|| anyhow::anyhow!("kind must be 'ticket', 'pullRequest' or 'link'"))?,
        _ if pull_request.is_some() => Kind::PullRequest,
        _ if key.as_deref().is_some_and(ticket_like) => Kind::Ticket,
        _ if parsed.as_ref().and_then(ticket_key).is_some() => Kind::Ticket,
        _ if url.is_some() => Kind::Link,
        _ if key.is_some() => Kind::Ticket,
        _ => bail!("a reference needs a key or a url"),
    };
    let key = match (kind, key) {
        (_, Some(key)) => key,
        (Kind::PullRequest, None) => match &pull_request {
            Some(pr) => format!("{}#{}", pr.repo.display(), pr.number),
            None => url.clone().unwrap_or_default(),
        },
        (Kind::Ticket, None) => parsed
            .as_ref()
            .and_then(ticket_key)
            .or_else(|| url.clone())
            .unwrap_or_default(),
        (Kind::Link, None) => url.clone().unwrap_or_default(),
    };
    if key.is_empty() {
        bail!("a reference needs a key or a url");
    }
    if key.chars().count() > 2048 {
        bail!("key must be at most 2048 characters");
    }
    Ok(Reference {
        kind,
        key,
        url,
        title,
        source,
        added_at: now,
        notify: None,
    })
}

/// One entry of a launch's `references`, in the fields
/// `sessions.attachReference` takes.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LaunchEntry {
    kind: Option<String>,
    key: Option<String>,
    url: Option<String>,
    title: Option<String>,
}

/// A launch's `references`: what the new session is about, checked before
/// anything starts so a bad one refuses the launch instead of being dropped.
/// Tickets and links only: a pull request is linked to a session that runs
/// (`sessions.attachReference`), where the hub can start watching it.
pub fn admit_launch(value: &Value, source: Source, now: i64) -> Result<Vec<Reference>> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let Some(entries) = value.as_array() else {
        bail!("references must be a list of {{ kind?, key?, url?, title? }}");
    };
    if entries.len() > MAX_PER_LAUNCH {
        bail!("a launch may carry at most {MAX_PER_LAUNCH} references");
    }
    entries
        .iter()
        .map(|entry| {
            let entry = serde_json::from_value::<LaunchEntry>(entry.clone())
                .map_err(|error| anyhow::anyhow!("references: {error}"))?;
            let reference = admit(
                Draft {
                    kind: entry.kind,
                    key: entry.key,
                    url: entry.url,
                    title: entry.title,
                },
                source,
                now,
            )?;
            if reference.kind == Kind::PullRequest {
                bail!(
                    "references: a launch takes tickets and links; attach {} once the session runs",
                    reference.key
                );
            }
            Ok(reference)
        })
        .collect()
}

/// What a detach did.
#[derive(Debug, PartialEq)]
pub enum Detached {
    Removed,
    Missing,
    /// An agent asked to remove what a person attached.
    Refused(String),
}

/// What an attach did.
#[derive(Debug, PartialEq)]
pub enum Attached {
    Added,
    Updated,
    Unchanged,
}

/// Put `reference` in a session's list, or update the one already there.
fn place(list: &mut Vec<Reference>, reference: &Reference) -> Result<Attached> {
    let Some(existing) = list
        .iter_mut()
        .find(|r| r.same(reference.kind, &reference.key))
    else {
        if list.len() >= MAX_PER_SESSION {
            bail!("a session may carry at most {MAX_PER_SESSION} references");
        }
        list.push(reference.clone());
        return Ok(Attached::Added);
    };
    let before = existing.clone();
    if reference.source == Source::User {
        if existing.source == Source::Agent && existing.notify.is_none() {
            existing.notify = reference.notify;
        }
        existing.source = Source::User;
        existing.key = reference.key.clone();
    }
    let owned = existing.source == reference.source;
    if reference.url.is_some() && (owned || existing.url.is_none()) {
        existing.url = reference.url.clone();
    }
    if reference.title.is_some() && (owned || existing.title.is_none()) {
        existing.title = reference.title.clone();
    }
    Ok(if *existing == before {
        Attached::Unchanged
    } else {
        Attached::Updated
    })
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    sessions: BTreeMap<String, Vec<Reference>>,
}

#[derive(Default)]
pub struct SessionReferences {
    path: Option<PathBuf>,
    state: Mutex<BTreeMap<String, Vec<Reference>>>,
    follows: OnceLock<Follows>,
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_BYTES && !id.chars().any(char::is_control)
}

impl SessionReferences {
    pub fn open(path: PathBuf) -> Self {
        let sessions = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<File>(&bytes) {
                Ok(file) => file
                    .sessions
                    .into_iter()
                    .filter(|(id, refs)| valid_id(id) && !refs.is_empty())
                    .map(|(id, mut refs)| {
                        refs.truncate(MAX_PER_SESSION);
                        (id, refs)
                    })
                    .collect(),
                Err(error) => {
                    eprintln!("session references were unreadable and start empty: {error}");
                    BTreeMap::new()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => {
                eprintln!("session references could not be read: {e}");
                BTreeMap::new()
            }
        };
        Self {
            path: Some(path),
            state: Mutex::new(sessions),
            follows: OnceLock::new(),
        }
    }

    /// Which tickets' changes are read, as the trackers' settings say. Until
    /// it is set, and for a second one, nothing changes.
    pub fn follow(&self, follows: Follows) {
        let _ = self.follows.set(follows);
    }

    /// For each reference, whether it is a ticket whose changes are read.
    fn followed(&self, list: &[Reference]) -> Vec<bool> {
        let keys: Vec<_> = list.iter().map(Reference::watched_key).collect();
        let tickets: Vec<_> = keys
            .iter()
            .zip(list)
            .filter_map(|(key, reference)| Some((key.clone()?, reference.url.clone())))
            .collect();
        let mut read = match self.follows.get() {
            Some(follows) if !tickets.is_empty() => follows(&tickets),
            _ => vec![true; tickets.len()],
        }
        .into_iter();
        keys.iter()
            .map(|key| key.is_some() && read.next() == Some(true))
            .collect()
    }

    /// For each of a session's references: `None` when it has no updates to
    /// report, as a link to an issue of a repository that is not the user's
    /// has none.
    pub fn updates(&self, list: &[Reference]) -> Vec<Option<Updates>> {
        let mut on = 0;
        list.iter()
            .zip(self.followed(list))
            .map(|(reference, followed)| {
                if !followed {
                    return None;
                }
                if !reference.notifies() {
                    return Some(Updates::Muted);
                }
                on += 1;
                Some(if on <= MAX_NOTIFYING {
                    Updates::On
                } else {
                    Updates::Limit
                })
            })
            .collect()
    }

    /// A session's references as clients read them: `notify` resolved to
    /// `updates`.
    pub fn shown(&self, list: &[Reference]) -> Value {
        list.iter()
            .zip(self.updates(list))
            .map(|(reference, updates)| {
                let mut value = json!(reference);
                if let Some(object) = value.as_object_mut() {
                    object.remove("notify");
                    if let Some(updates) = updates {
                        object.insert("updates".into(), json!(updates));
                    }
                }
                value
            })
            .collect()
    }

    pub fn get(&self, session: &str) -> Vec<Reference> {
        self.state
            .lock()
            .unwrap()
            .get(session)
            .cloned()
            .unwrap_or_default()
    }

    /// Attach `reference` to `session`. Attaching one it already has fills in
    /// or changes its URL and title, except that an agent never rewrites what
    /// a person attached; a person attaching an agent's makes it theirs.
    pub fn attach(&self, session: &str, reference: Reference) -> Result<Attached> {
        if !valid_id(session) {
            bail!("sessionId is invalid");
        }
        let mut outcome = Attached::Added;
        self.update(|sessions| {
            outcome = place(sessions.entry(session.to_owned()).or_default(), &reference)?;
            Ok(())
        })?;
        Ok(outcome)
    }

    /// Attach everything a launch brings to `session`, in one write: all of
    /// it or none. Repeating it changes nothing.
    pub fn attach_all(&self, session: &str, references: &[Reference]) -> Result<()> {
        if !valid_id(session) {
            bail!("sessionId is invalid");
        }
        self.update(|sessions| {
            let list = sessions.entry(session.to_owned()).or_default();
            for reference in references {
                place(list, reference)?;
            }
            Ok(())
        })
    }

    /// Remove `(kind, key)` from `session`. An agent may not remove what a
    /// person attached.
    pub fn detach(&self, session: &str, kind: Kind, key: &str, source: Source) -> Result<Detached> {
        let mut outcome = Detached::Missing;
        self.update(|sessions| {
            let Some(list) = sessions.get_mut(session) else {
                return Ok(());
            };
            let Some(at) = list.iter().position(|r| r.same(kind, key)) else {
                return Ok(());
            };
            if source == Source::Agent && list[at].source == Source::User {
                outcome = Detached::Refused(format!(
                    "the user attached {}; ask them to remove it",
                    list[at].key
                ));
                return Ok(());
            }
            list.remove(at);
            outcome = Detached::Removed;
            Ok(())
        })?;
        Ok(outcome)
    }

    /// Whether `session`'s agent is told what changes on the ticket `key`.
    /// The answer says whether that changed anything.
    pub fn set_notify(&self, session: &str, key: &str, notify: bool) -> Result<bool> {
        let mut changed = false;
        self.update(|sessions| {
            let Some(reference) = sessions
                .get_mut(session)
                .and_then(|list| list.iter_mut().find(|r| r.same(Kind::Ticket, key)))
            else {
                bail!("{key} is not attached to this session");
            };
            if self.followed(std::slice::from_ref(reference)) != [true] {
                bail!(
                    "only tickets in Jira, or in a repository listed in Settings, report what changes on them"
                );
            }
            changed = reference.notifies() != notify;
            reference.notify = Some(notify);
            Ok(())
        })?;
        Ok(changed)
    }

    /// The tickets whose changes `session`'s agent is told: (key, web
    /// address).
    pub fn notifying(&self, session: &str) -> Vec<(String, Option<String>)> {
        let list = self.get(session);
        list.iter()
            .zip(self.updates(&list))
            .filter(|(_, updates)| *updates == Some(Updates::On))
            .filter_map(|(r, _)| Some((r.watched_key()?, r.url.clone())))
            .collect()
    }

    /// `to` continues `from`: what is attached goes along, before what `to`
    /// was started with.
    pub fn hand_over(&self, from: &str, to: &str) -> Result<()> {
        if self.get(from).is_empty() {
            return Ok(());
        }
        self.update(|sessions| {
            let mut list = sessions.remove(from).unwrap_or_default();
            for reference in sessions.remove(to).unwrap_or_default() {
                place(&mut list, &reference)?;
            }
            sessions.insert(to.to_owned(), list);
            Ok(())
        })
    }

    /// Drop everything attached to a session deleted for good. Whether there
    /// was anything.
    pub fn forget(&self, session: &str) -> Result<bool> {
        if self.get(session).is_empty() {
            return Ok(false);
        }
        self.update(|sessions| {
            sessions.remove(session);
            Ok(())
        })?;
        Ok(true)
    }

    /// Every session with a reference matching `words`, each with its
    /// matching references.
    pub fn search(&self, words: &Words) -> Vec<(String, Vec<Reference>)> {
        let mut found: Vec<(String, Vec<Reference>)> = self
            .state
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(id, refs)| {
                let hits: Vec<Reference> =
                    refs.iter().filter(|r| r.matches(words)).cloned().collect();
                (!hits.is_empty()).then(|| (id.clone(), hits))
            })
            .collect();
        let newest = |refs: &[Reference]| refs.iter().map(|r| r.added_at).max().unwrap_or(0);
        found.sort_by_key(|(_, refs)| std::cmp::Reverse(newest(refs)));
        found
    }

    /// Adds `references` to a session snapshot that has any.
    pub fn enrich(&self, mut row: Value) -> Value {
        let Some(id) = crate::services::sessions::row::SessionRow::new(&row).id_wire() else {
            return row;
        };
        let refs = self.get(id);
        if !refs.is_empty()
            && let Some(object) = row.as_object_mut()
        {
            object.insert("references".into(), self.shown(&refs));
        }
        row
    }

    fn update(
        &self,
        change: impl FnOnce(&mut BTreeMap<String, Vec<Reference>>) -> Result<()>,
    ) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let mut next = state.clone();
        change(&mut next)?;
        next.retain(|_, refs| !refs.is_empty());
        if next.len() > MAX_SESSIONS {
            let mut touched: Vec<(i64, String)> = next
                .iter()
                .map(|(id, refs)| {
                    (
                        refs.iter().map(|r| r.added_at).max().unwrap_or(0),
                        id.clone(),
                    )
                })
                .collect();
            touched.sort();
            for (_, id) in touched.into_iter().take(next.len() - MAX_SESSIONS) {
                next.remove(&id);
            }
        }
        if next == *state {
            return Ok(());
        }
        if let Some(path) = &self.path {
            let bytes = serde_json::to_vec_pretty(&File {
                sessions: next.clone(),
            })?;
            crate::services::shell::config::atomic_bytes(path, &bytes)?;
        }
        *state = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(kind: Option<&str>, key: Option<&str>, url: Option<&str>) -> Draft {
        Draft {
            kind: kind.map(Into::into),
            key: key.map(Into::into),
            url: url.map(Into::into),
            title: None,
        }
    }

    #[test]
    fn kinds_and_keys_are_inferred() {
        let r = admit(draft(None, Some("PROJ-7"), None), Source::User, 1).unwrap();
        assert_eq!((r.kind, r.key.as_str()), (Kind::Ticket, "PROJ-7"));
        let r = admit(draft(None, Some("#12"), None), Source::User, 1).unwrap();
        assert_eq!(r.kind, Kind::Ticket);
        let r = admit(
            draft(None, None, Some("https://github.com/acme/app/pull/42")),
            Source::User,
            1,
        )
        .unwrap();
        assert_eq!((r.kind, r.key.as_str()), (Kind::PullRequest, "acme/app#42"));
        let r = admit(
            draft(None, None, Some("https://acme.atlassian.net/browse/PROJ-9")),
            Source::User,
            1,
        )
        .unwrap();
        assert_eq!((r.kind, r.key.as_str()), (Kind::Ticket, "PROJ-9"));
        let r = admit(
            draft(
                None,
                None,
                Some("https://linear.app/acme/issue/ENG-12/fix-it"),
            ),
            Source::User,
            1,
        )
        .unwrap();
        assert_eq!((r.kind, r.key.as_str()), (Kind::Ticket, "ENG-12"));
        let r = admit(
            draft(None, None, Some("https://github.com/acme/app/issues/5")),
            Source::User,
            1,
        )
        .unwrap();
        assert_eq!((r.kind, r.key.as_str()), (Kind::Ticket, "acme/app#5"));
        let r = admit(
            draft(None, None, Some("https://example.com/doc")),
            Source::User,
            1,
        )
        .unwrap();
        assert_eq!(
            (r.kind, r.key.as_str()),
            (Kind::Link, "https://example.com/doc")
        );
        assert!(admit(draft(None, None, None), Source::User, 1).is_err());
        assert!(admit(draft(Some("bogus"), Some("x"), None), Source::User, 1).is_err());
        assert!(admit(draft(None, None, Some("ftp://x/y")), Source::User, 1).is_err());
        assert!(
            admit(
                draft(None, None, Some("https://u:p@example.com/")),
                Source::User,
                1
            )
            .is_err()
        );
    }

    #[test]
    fn a_launch_brings_checked_tickets_and_links_all_or_nothing() {
        let refs = admit_launch(
            &json!([
                {"kind": "ticket", "key": "PROJ-7", "title": "Fix login",
                 "url": "https://acme.atlassian.net/browse/PROJ-7"},
                {"url": "https://docs.example.com/a"},
            ]),
            Source::User,
            5,
        )
        .unwrap();
        assert_eq!(refs.len(), 2);
        assert_eq!((refs[0].kind, refs[0].source), (Kind::Ticket, Source::User));
        assert_eq!(refs[1].kind, Kind::Link);
        assert!(
            admit_launch(&Value::Null, Source::User, 1)
                .unwrap()
                .is_empty()
        );
        for bad in [
            json!("PROJ-7"),
            json!(["PROJ-7"]),
            json!([{}]),
            json!([{"key": 7}]),
            json!([{"key": "PROJ-7", "source": "agent"}]),
            json!([{"key": "PROJ-7", "url": "file:///etc/passwd"}]),
            json!([{"url": "https://github.com/acme/app/pull/42"}]),
            json!(vec![json!({"key": "PROJ-7"}); MAX_PER_LAUNCH + 1]),
        ] {
            assert!(admit_launch(&bad, Source::User, 1).is_err(), "{bad}");
        }

        let store = SessionReferences::default();
        store.attach_all("s", &refs).unwrap();
        store.attach_all("s", &refs).unwrap();
        assert_eq!(store.get("s"), refs, "a replay adds nothing");
        // Past the session's bound nothing of the launch is kept.
        for n in 0..MAX_PER_SESSION - 1 {
            let key = format!("FULL-{}", n + 1);
            let reference = admit(draft(None, Some(&key), None), Source::User, 1).unwrap();
            store.attach("full", reference).unwrap();
        }
        assert!(store.attach_all("full", &refs).is_err());
        assert_eq!(store.get("full").len(), MAX_PER_SESSION - 1);
    }

    #[test]
    fn attaching_again_updates_and_agents_never_override_people() {
        let store = SessionReferences::default();
        let mut ticket = admit(draft(None, Some("PROJ-7"), None), Source::User, 1).unwrap();
        assert_eq!(store.attach("s", ticket.clone()).unwrap(), Attached::Added);
        assert_eq!(
            store.attach("s", ticket.clone()).unwrap(),
            Attached::Unchanged
        );

        // An agent may fill in what is missing but not rewrite it.
        let mut agent = admit(draft(None, Some("proj-7"), None), Source::Agent, 2).unwrap();
        agent.title = Some("Fix login".into());
        assert_eq!(store.attach("s", agent.clone()).unwrap(), Attached::Updated);
        agent.title = Some("Something else".into());
        assert_eq!(store.attach("s", agent).unwrap(), Attached::Unchanged);
        let refs = store.get("s");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].title.as_deref(), Some("Fix login"));
        assert_eq!(refs[0].source, Source::User);

        // A person may.
        ticket.title = Some("Fix the login page".into());
        assert_eq!(store.attach("s", ticket).unwrap(), Attached::Updated);
        assert_eq!(
            store.get("s")[0].title.as_deref(),
            Some("Fix the login page")
        );

        // An agent cannot remove it; a person can.
        assert!(matches!(
            store
                .detach("s", Kind::Ticket, "PROJ-7", Source::Agent)
                .unwrap(),
            Detached::Refused(_)
        ));
        assert_eq!(
            store
                .detach("s", Kind::Ticket, "proj-7", Source::User)
                .unwrap(),
            Detached::Removed
        );
        assert!(store.get("s").is_empty());
    }

    #[test]
    fn a_session_carries_many_and_an_agent_removes_its_own() {
        let store = SessionReferences::default();
        for key in ["PROJ-7", "PROJ-8", "#12"] {
            let r = admit(draft(None, Some(key), None), Source::Agent, 1).unwrap();
            store.attach("s", r).unwrap();
        }
        assert_eq!(store.get("s").len(), 3);
        assert_eq!(
            store
                .detach("s", Kind::Ticket, "PROJ-8", Source::Agent)
                .unwrap(),
            Detached::Removed
        );
        assert_eq!(
            store
                .detach("s", Kind::Ticket, "PROJ-8", Source::Agent)
                .unwrap(),
            Detached::Missing
        );
        assert_eq!(store.get("s").len(), 2);
        for n in 0..MAX_PER_SESSION - 2 {
            let r = admit(draft(None, Some(&format!("X-{n}")), None), Source::User, 1).unwrap();
            store.attach("s", r).unwrap();
        }
        let r = admit(draft(None, Some("Y-1"), None), Source::User, 1).unwrap();
        assert!(store.attach("s", r).is_err());
    }

    #[test]
    fn users_tickets_report_and_agents_wait_for_the_user() {
        let store = SessionReferences::default();
        let ticket = |key: &str, source| admit(draft(None, Some(key), None), source, 1).unwrap();
        let states = |store: &SessionReferences| -> Vec<Value> {
            let shown = store.shown(&store.get("s"));
            let list = shown.as_array().unwrap().iter();
            assert!(list.clone().all(|r| r.get("notify").is_none()));
            list.map(|r| r["updates"].clone()).collect()
        };
        store.attach("s", ticket("PROJ-1", Source::User)).unwrap();
        store.attach("s", ticket("PROJ-2", Source::Agent)).unwrap();
        // Not Jira's: a number, and another tracker's key.
        store.attach("s", ticket("#12", Source::User)).unwrap();
        let linear = "https://linear.app/acme/issue/ENG-12/fix-it";
        let linear = admit(draft(None, None, Some(linear)), Source::User, 1).unwrap();
        store.attach("s", linear).unwrap();
        assert_eq!(
            states(&store),
            [json!("on"), json!("muted"), Value::Null, Value::Null]
        );
        assert_eq!(store.notifying("s"), [("PROJ-1".to_owned(), None)]);
        for key in ["#12", "ENG-12", "PROJ-9"] {
            assert!(store.set_notify("s", key, true).is_err(), "{key}");
        }

        // The user's choice outlives attaching the ticket again.
        assert!(store.set_notify("s", "proj-1", false).unwrap());
        assert!(!store.set_notify("s", "PROJ-1", false).unwrap());
        store.attach("s", ticket("PROJ-1", Source::User)).unwrap();
        assert!(store.set_notify("s", "PROJ-2", true).unwrap());
        assert_eq!(states(&store)[..2], [json!("muted"), json!("on")]);

        // A caller who only says it is the user turns nothing on, whether
        // it attaches a ticket, takes one over or puts one back.
        store.attach("t", ticket("PROJ-3", Source::Agent)).unwrap();
        for key in ["PROJ-3", "PROJ-4"] {
            let claimed = ticket(key, Source::User).unconfirmed();
            store.attach("t", claimed).unwrap();
        }
        assert!(store.notifying("t").is_empty());
        // The user attaching an agent's ticket does.
        store.attach("u", ticket("PROJ-3", Source::Agent)).unwrap();
        store.attach("u", ticket("PROJ-3", Source::User)).unwrap();
        assert_eq!(store.notifying("u").len(), 1);
    }

    #[test]
    fn a_session_hears_of_its_first_five_tickets() {
        let store = SessionReferences::default();
        for n in 1..=7 {
            let key = format!("PROJ-{n}");
            let ticket = admit(draft(None, Some(&key), None), Source::User, n).unwrap();
            store.attach("s", ticket).unwrap();
        }
        let states = store.updates(&store.get("s"));
        assert_eq!(states[4], Some(Updates::On));
        assert_eq!(states[5..], [Some(Updates::Limit), Some(Updates::Limit)]);
        assert_eq!(store.notifying("s").len(), MAX_NOTIFYING);
        store.set_notify("s", "PROJ-2", false).unwrap();
        let states = store.updates(&store.get("s"));
        assert_eq!(states[1], Some(Updates::Muted));
        assert_eq!(states[5..], [Some(Updates::On), Some(Updates::Limit)]);
    }

    #[test]
    fn search_matches_whole_numbers_and_enrich_adds_the_list() {
        let store = SessionReferences::default();
        let mut r = admit(draft(None, Some("PROJ-71"), None), Source::User, 1).unwrap();
        r.title = Some("Login is slow".into());
        store.attach("a", r).unwrap();
        store
            .attach(
                "b",
                admit(draft(None, Some("#12"), None), Source::User, 2).unwrap(),
            )
            .unwrap();
        let needle = Words::new;
        assert!(store.search(&needle("proj-7")).is_empty());
        assert_eq!(store.search(&needle("proj-71"))[0].0, "a");
        assert_eq!(store.search(&needle("login"))[0].0, "a");
        assert_eq!(store.search(&needle("slow proj-71 login"))[0].0, "a");
        assert_eq!(store.search(&needle("#12"))[0].0, "b");
        assert_eq!(store.search(&needle("12"))[0].0, "b");
        assert!(store.search(&needle("1")).is_empty());

        let row = store.enrich(json!({"sessionId":"b"}));
        assert_eq!(row["references"][0]["key"], "#12");
        assert_eq!(row["references"][0]["kind"], "ticket");
        assert!(
            store
                .enrich(json!({"sessionId":"c"}))
                .get("references")
                .is_none()
        );
    }

    #[test]
    fn the_document_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session-references.json");
        let store = SessionReferences::open(path.clone());
        store
            .attach(
                "s",
                admit(draft(None, Some("PROJ-7"), None), Source::User, 1).unwrap(),
            )
            .unwrap();
        let reopened = SessionReferences::open(path);
        assert_eq!(reopened.get("s")[0].key, "PROJ-7");
        reopened.forget("s").unwrap();
        assert!(reopened.get("s").is_empty());
    }
}
