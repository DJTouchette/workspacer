//! What an issue tracker does for the rest of Tickets, and which one a
//! ticket is on.
//!
//! No bus call names a tracker: a key says it by its shape. `PROJ-12` is
//! Jira's; `owner/repo#12` is an issue of the repository, on whichever
//! server `tickets.<tracker>.projects` lists it for. A repository nobody
//! listed is refused, so a key read from a web page or an agent's message
//! leads nowhere the user did not choose.
use super::{
    changes::{Detail, Rows},
    forge::Forge,
    forms::{CreateForm, IssueType, Move, Project},
    github::Github,
    jira::{self, Jira},
    model::{List, Summary, Ticket},
    write::{Outcome, Prepared, Write},
};
use anyhow::{Result, anyhow, bail};
use serde_json::Value;
use std::{future::Future, sync::LazyLock, time::Duration};

/// An API call (not an attachment download), and how much of its answer is read.
const API_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a read may take in all, waits for a rate limit included: less
/// than the 30 seconds a bus call has.
const READ_BUDGET: Duration = Duration::from_secs(24);
const RESPONSE_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum TrackerId {
    Jira,
    Gitlab,
    Gitea,
    Github,
}

impl TrackerId {
    /// A repository listed for several is on the first of them.
    pub(crate) const ALL: [Self; 4] = [Self::Jira, Self::Gitlab, Self::Gitea, Self::Github];

    /// As in config.yaml and on the bus.
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Jira => "jira",
            Self::Gitlab => "gitlab",
            Self::Gitea => "gitea",
            Self::Github => "github",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Jira => "Jira",
            Self::Gitlab => "GitLab",
            Self::Gitea => "Gitea",
            Self::Github => "GitHub",
        }
    }

    /// The setting that says where it is.
    pub(super) fn site_setting(self) -> &'static str {
        match self {
            Self::Jira => "tickets.jira.site",
            Self::Gitlab => "gitServers.gitlab.site",
            Self::Gitea => "gitServers.gitea.site",
            Self::Github => "tickets.github.site",
        }
    }

    /// A ticket's page on `site`.
    pub(super) fn page(self, site: &str, key: &str) -> String {
        match (self, key.rsplit_once('#')) {
            (Self::Gitlab, Some((project, number))) => {
                format!("{site}/{project}/-/issues/{number}")
            }
            (Self::Gitea | Self::Github, Some((project, number))) => {
                format!("{site}/{project}/issues/{number}")
            }
            _ => format!("{site}/browse/{key}"),
        }
    }

    pub(super) fn project_page(self, site: &str, project: &str) -> String {
        match self {
            Self::Jira => format!("{site}/browse/{project}"),
            _ => format!("{site}/{project}"),
        }
    }
}

/// `owner/repo`, or on GitLab `group/subgroup/repo`.
static REPOSITORY: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[A-Za-z0-9_.-]+(/[A-Za-z0-9_.-]+)+$").unwrap());
static NUMBER: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[1-9][0-9]{0,9}$").unwrap());

/// A repository's path, without a segment that means another place in a URL.
pub(super) fn repository(raw: &str) -> Option<&str> {
    let path = raw.trim();
    (path.len() <= 255
        && REPOSITORY.is_match(path)
        && path.split('/').all(|part| part != "." && part != ".."))
    .then_some(path)
}

/// `owner/repo#12` as its repository and number.
pub(super) fn issue(key: &str) -> Option<(&str, &str)> {
    let (project, number) = key.trim().rsplit_once('#')?;
    Some((
        repository(project)?,
        NUMBER.is_match(number).then_some(number)?,
    ))
}

/// A ticket's key in its tracker's spelling, or why it is not one.
pub(crate) fn key(raw: &str) -> Result<String> {
    if !raw.contains('/') {
        return jira::key(raw);
    }
    match issue(raw) {
        Some((project, number)) => Ok(format!("{project}#{number}")),
        None => bail!("`{}` is not a ticket key like owner/repo#12", raw.trim()),
    }
}

/// A project's key, or why it is not one.
pub(super) fn project(raw: &str) -> Result<String> {
    if !raw.contains('/') {
        return jira::project(raw);
    }
    match repository(raw) {
        Some(project) => Ok(project.to_owned()),
        None => bail!("`{}` is not a repository like owner/repo", raw.trim()),
    }
}

/// What `#…` in the composer looks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Query {
    /// Nothing typed: my open tickets and what I looked at lately.
    Recent,
    /// `PROJ-123` or `owner/repo#123`.
    Key(String),
    /// `123`: that number in each configured project, and recent tickets
    /// whose number starts with it.
    Number(String),
    /// Words of a title.
    Text(String),
}

impl Query {
    pub(crate) fn parse(raw: &str) -> Self {
        let raw = raw.trim().trim_start_matches('#');
        if raw.is_empty() {
            Query::Recent
        } else if let Ok(key) = key(raw) {
            Query::Key(key)
        } else if raw.len() <= 10 && raw.bytes().all(|b| b.is_ascii_digit()) {
            Query::Number(raw.trim_start_matches('0').to_owned())
        } else {
            Query::Text(raw.chars().take(200).collect())
        }
    }
}

/// One tracker, as the user signed in to it, for the length of one call.
pub(crate) trait TicketProvider: Send + Sync {
    fn id(&self) -> TrackerId;
    /// Its address: where every key's page is.
    fn site(&self) -> &str;
    /// Why tickets cannot be changed this way.
    fn writable(&self) -> Result<()>;

    fn page(&self, key: &str) -> String {
        self.id().page(self.site(), key)
    }

    /// Who is signed in; empty when it does not say.
    fn whoami(&self) -> impl Future<Output = Result<String>> + Send;
    /// Open tickets assigned to the user.
    fn mine(&self, limit: usize) -> impl Future<Output = Result<List>> + Send;
    fn look_up(&self, query: &Query, limit: usize) -> impl Future<Output = Result<List>> + Send;
    /// One ticket's row; `None` when there is none, or the user cannot see it.
    fn find(&self, key: &str) -> impl Future<Output = Result<Option<Summary>>> + Send;
    fn get(&self, key: &str) -> impl Future<Output = Result<Ticket>> + Send;

    /// The moves the user may make now.
    fn moves(&self, key: &str) -> impl Future<Output = Result<Vec<Move>>> + Send;
    /// Projects to create tickets in, and whether there are more.
    fn projects(&self, query: &str) -> impl Future<Output = Result<(Vec<Project>, bool)>> + Send;
    fn issue_types(&self, project: &str) -> impl Future<Output = Result<Vec<IssueType>>> + Send;
    /// What creating a ticket takes; `issue_type` is an id or a name.
    fn create_form(
        &self,
        project: &str,
        issue_type: &str,
    ) -> impl Future<Output = Result<CreateForm>> + Send;

    /// Tickets at a glance, for the watch.
    fn rows(&self, keys: &[String]) -> impl Future<Output = Rows> + Send;
    /// A ticket in full, and the ids of each comment's author.
    fn detail(&self, key: &str) -> impl Future<Output = Result<(Detail, Vec<Vec<String>>)>> + Send;
    /// The ids the user goes by.
    fn my_ids(&self) -> impl Future<Output = Result<Vec<String>>> + Send;

    /// `write` against the tracker as it is now, reads only.
    fn prepare(&self, write: &Write) -> impl Future<Output = Result<Prepared, Outcome>> + Send;
    /// The request that makes a prepared write, signed in.
    fn request(
        &self,
        client: &reqwest::Client,
        prepared: &Prepared,
    ) -> Result<reqwest::RequestBuilder>;
    /// The key of the ticket that a create in `project` answered with.
    fn created(&self, project: &str, answer: &Value) -> Option<String>;
    /// The tracker's own words in a failed answer.
    fn error_message(&self, body: &str) -> String;
    /// What to do about a refused token.
    fn bad_token(&self) -> String;
}

/// A tracker ready for a call.
pub(crate) enum Tracker {
    Jira(Jira),
    Forge(Forge),
    Github(Github),
}

/// Run `$body` with `$tracker`'s implementation bound to `$provider`.
macro_rules! with_tracker {
    ($tracker:expr, |$provider:ident| $body:expr) => {
        match $tracker {
            $crate::services::workspace::tickets::tracker::Tracker::Jira($provider) => $body,
            $crate::services::workspace::tickets::tracker::Tracker::Forge($provider) => $body,
            $crate::services::workspace::tickets::tracker::Tracker::Github($provider) => $body,
        }
    };
}
pub(super) use with_tracker;

/// One answer, read whole (up to [`RESPONSE_LIMIT`]).
pub(super) struct Answer {
    pub status: reqwest::StatusCode,
    /// How long the tracker asks to wait, if it does.
    pub retry_after: Option<Duration>,
    pub body: String,
}

/// Send a request and read its answer. The error keeps the `reqwest::Error`,
/// which says whether the request could have left this machine.
pub(super) async fn answer(by: TrackerId, request: reqwest::RequestBuilder) -> Result<Answer> {
    let failed = |error: reqwest::Error| {
        let message = format!("{} request failed: {error}", by.label());
        anyhow::Error::new(error).context(message)
    };
    let mut response = request.send().await.map_err(failed)?;
    let mut status = response.status();
    let header = |name: &str| response.headers().get(name)?.to_str().ok();
    let retry_after = header("retry-after").and_then(retry_after).or_else(|| {
        used_up(
            header("x-ratelimit-remaining")?,
            header("x-ratelimit-reset")?,
        )
    });
    // GitHub may refuse for its limits the way it refuses for permissions.
    if by == TrackerId::Github && status == 403 && retry_after.is_some() {
        status = reqwest::StatusCode::TOO_MANY_REQUESTS;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        if bytes.len() + chunk.len() > RESPONSE_LIMIT {
            bail!(
                "{}'s answer is larger than {} MiB",
                by.label(),
                RESPONSE_LIMIT / (1024 * 1024)
            );
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Answer {
        status,
        retry_after,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

/// A read, `request` built for each try. A 429 is waited out within
/// [`READ_BUDGET`]; a longer wait is reported ([`Throttled`]).
pub(super) async fn read(
    by: TrackerId,
    request: impl Fn() -> reqwest::RequestBuilder,
) -> Result<Answer> {
    let started = tokio::time::Instant::now();
    let mut backoff = Duration::from_secs(1);
    loop {
        let left = READ_BUDGET.saturating_sub(started.elapsed());
        // The composer's menu waits on searches: fail well before an
        // attachment download would.
        let answer = answer(by, request().timeout(API_TIMEOUT.min(left))).await?;
        if answer.status != 429 {
            return Ok(answer);
        }
        let wait = answer.retry_after.unwrap_or(backoff);
        // Leave the next try time to answer.
        if started.elapsed() + wait > READ_BUDGET / 2 {
            return Err(anyhow!(Throttled {
                by,
                wait: answer.retry_after
            }));
        }
        tokio::time::sleep(wait).await;
        backoff *= 2;
    }
}

/// `Retry-After`: seconds, or a date.
fn retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let at = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    let wait = at.signed_duration_since(chrono::Utc::now());
    Some(wait.to_std().unwrap_or_default())
}

/// How long until GitHub's limit starts anew (`reset`, epoch seconds), when
/// nothing is left of it.
fn used_up(remaining: &str, reset: &str) -> Option<Duration> {
    if remaining.trim() != "0" {
        return None;
    }
    let reset: i64 = reset.trim().parse().ok()?;
    let left = reset.saturating_sub(chrono::Utc::now().timestamp());
    Some(Duration::from_secs(u64::try_from(left).unwrap_or_default()))
}

/// The tracker is rate limiting this account.
#[derive(Debug)]
pub(super) struct Throttled {
    pub by: TrackerId,
    /// What it asked for, if it said.
    pub wait: Option<Duration>,
}

impl std::fmt::Display for Throttled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let by = self.by.label();
        match self.wait {
            Some(wait) => write!(
                f,
                "{by} is limiting requests; try again in {} seconds",
                wait.as_secs().max(1)
            ),
            None => write!(f, "{by} is limiting requests; try again in a minute"),
        }
    }
}

impl std::error::Error for Throttled {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_say_which_kind_of_tracker_they_are_on() {
        assert_eq!(key(" proj-12 ").unwrap(), "PROJ-12");
        assert_eq!(key("Group/sub/app#12").unwrap(), "Group/sub/app#12");
        for bad in [
            "a/b", "a/b#0", "a/b#x", "a/../b#1", "a//b#1", "/b#1", "a/b c#1", "a/b#1/x",
        ] {
            assert!(key(bad).is_err(), "{bad}");
        }
        assert_eq!(project("a/b").unwrap(), "a/b");
        assert!(project("a/b?x").is_err());
        assert_eq!(Query::parse("a/b#7"), Query::Key("a/b#7".into()));
        assert_eq!(Query::parse("a/b"), Query::Text("a/b".into()));
    }
}
