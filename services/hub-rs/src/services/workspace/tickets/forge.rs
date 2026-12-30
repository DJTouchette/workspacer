//! The issues of repositories on the user's GitLab or Gitea server, as
//! tickets.
//!
//! ```yaml
//! gitServers:
//!   gitlab: {site: https://gitlab.acme.com, tokenFile: ~/.config/workspacer/gitlab-token}
//! tickets:
//!   gitlab: {projects: [group/app, group/sub/lib]}
//! ```
//!
//! The server and its token are the ones pull requests use (`servers`);
//! `projects` says whose issues are tickets, and only those are ever read or
//! changed. An issue is open or closed: closing and reopening are its moves.
use super::{
    changes::{Detail, Move as LastMove, Remark, Rows},
    forms::{
        Answers, Choice, CreateForm, Field, FieldAnswer, FieldKind, IssueType, Move, Presence,
        Project,
    },
    model::{Attachment, Comment, List, StatusCategory, Summary, Ticket},
    tracker::{self, Query, TicketProvider, TrackerId},
    write::{Effect, Outcome, Prepared, Write, no_such_move, rejected, unread},
};
use crate::services::workspace::{
    pull_requests::{
        credentials::install_hint,
        remote::{Kind, encode},
    },
    servers::{self, Server},
};
use anyhow::{Result, anyhow, bail};
use futures_util::{StreamExt, future::try_join_all, stream};
use reqwest::Method;
use serde_json::{Value, json};
use std::path::Path;

/// Rows of one list read; also how many comments, the newest.
const PAGE: usize = 100;
/// Repositories a tracker may list: each is asked on its own.
const MAX_PROJECTS: usize = 30;
/// Pages of an issue's history read.
const HISTORY_PAGES: usize = 6;
const CLOSE: &str = "1";
const REOPEN: &str = "2";
/// The only type of ticket there is.
const ISSUE: &str = "1";
pub(super) const ASSIGNEE: &str = "assignee";

/// `tickets.<tracker>` with the server it is on.
#[derive(Clone, Debug, Default)]
pub(crate) struct Settings {
    /// None when `gitServers` has no such server.
    pub server: Option<Server>,
    pub projects: Vec<String>,
    /// What is wrong with either, for `tickets.providers`.
    pub problems: Vec<String>,
}

pub(super) fn kind(on: TrackerId) -> Kind {
    match on {
        TrackerId::Github => Kind::Github,
        TrackerId::Gitlab => Kind::Gitlab,
        _ => Kind::Gitea,
    }
}

/// Where `on` is: GitHub's site is `tickets.github.site`, which only GitHub
/// Enterprise needs, and `gh` holds the sign-in; the others' is in
/// `gitServers`.
fn server(config: &Value, on: TrackerId, home: Option<&Path>) -> Result<Option<Server>> {
    if on != TrackerId::Github {
        return servers::read(config, kind(on), home);
    }
    let setting = on.site_setting();
    let site = match config["tickets"]["github"]["site"].as_str().map(str::trim) {
        None | Some("") => "https://github.com".to_owned(),
        Some(site) => servers::site_url(site, setting)?,
    };
    let host = site.strip_prefix("https://").unwrap_or(&site).to_owned();
    if host.trim_start_matches("http://").contains('/') {
        bail!("{setting} must be the server's root, like https://github.acme.com");
    }
    let host = match host.as_str() {
        "www.github.com" | "api.github.com" => "github.com".to_owned(),
        _ => host,
    };
    Ok(Some(Server {
        kind: Kind::Github,
        host,
        token_file: None,
    }))
}

/// How to sign in to `on`.
pub(super) fn hint(on: TrackerId) -> String {
    install_hint(kind(on))
}

impl Settings {
    pub(crate) fn read(config: &Value, on: TrackerId, home: Option<&Path>) -> Self {
        let mut settings = Self::default();
        match server(config, on, home) {
            Ok(server) => settings.server = server,
            Err(error) => settings.problems.push(error.to_string()),
        }
        let setting = format!("tickets.{}.projects", on.id());
        for project in config["tickets"][on.id()]["projects"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let known = tracker::repository(project)
                .filter(|path| on == TrackerId::Gitlab || path.matches('/').count() == 1);
            match known {
                Some(path) if settings.lists(path).is_some() => {}
                Some(_) if settings.projects.len() == MAX_PROJECTS => {
                    settings
                        .problems
                        .push(format!("{setting}: only the first {MAX_PROJECTS} are used"));
                    break;
                }
                Some(path) => settings.projects.push(path.to_owned()),
                None => settings.problems.push(format!(
                    "{setting}: `{project}` is not a repository like owner/repo"
                )),
            }
        }
        settings
    }

    /// The listed spelling of `project`.
    pub(super) fn lists(&self, project: &str) -> Option<&String> {
        self.projects
            .iter()
            .find(|known| known.eq_ignore_ascii_case(project))
    }

    pub(super) fn site(&self) -> Result<String> {
        match &self.server {
            Some(server) => Ok(servers::base(&server.host)),
            None => bail!("{}", self.problems.first().cloned().unwrap_or_default()),
        }
    }
}

/// The issue does not exist, or the user cannot see it.
#[derive(Debug)]
struct Missing(String);

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Missing {}

pub(crate) struct Forge {
    pub(super) client: reqwest::Client,
    pub(super) on: TrackerId,
    pub(super) site: String,
    pub(super) token: String,
    pub(super) projects: Vec<String>,
}

impl Forge {
    fn gitlab(&self) -> bool {
        self.on == TrackerId::Gitlab
    }

    fn api(&self, path: &str) -> String {
        let root = if self.gitlab() { "/api/v4" } else { "/api/v1" };
        format!("{}{root}{path}", self.site)
    }

    async fn read(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let name = self.on.label();
        let url = self.api(path);
        let answer = tracker::read(self.on, || {
            self.client
                .get(&url)
                .query(query)
                .bearer_auth(&self.token)
                .header("Accept", "application/json")
        })
        .await?;
        match answer.status.as_u16() {
            200..=299 => serde_json::from_str(&answer.body)
                .map_err(|_| anyhow!("{name} returned a response that is not JSON")),
            401 => bail!(self.bad_token()),
            // Its own answer, not a page of some other server.
            404 if serde_json::from_str::<Value>(&answer.body).is_ok() => Err(anyhow!(Missing(
                format!("{name} returned 404 Not Found: {}", message(&answer.body))
            ))),
            _ => bail!(
                "{name} returned {}: {}",
                answer.status,
                message(&answer.body)
            ),
        }
    }

    async fn rows_of(&self, path: &str, query: &[(&str, &str)]) -> Result<Vec<Value>> {
        match self.read(path, query).await? {
            Value::Array(rows) => Ok(rows),
            _ => bail!("{} did not return a list", self.on.label()),
        }
    }

    async fn me(&self) -> Result<Value> {
        self.read("/user", &[]).await
    }

    /// Which of the listed repositories cannot be read, and why.
    pub(super) async fn unreadable(&self) -> Vec<String> {
        stream::iter(self.projects.clone())
            .map(|project| async move {
                let error = self.read(&self.project_path(&project), &[]).await.err()?;
                Some(if error.is::<Missing>() {
                    self.no_repository(&project)
                } else {
                    format!("{project}: {error}")
                })
            })
            .buffered(4)
            .filter_map(std::future::ready)
            .collect()
            .await
    }

    fn no_repository(&self, project: &str) -> String {
        no_repository(self.on, project)
    }

    fn login(&self, user: &Value) -> String {
        let key = if self.gitlab() { "username" } else { "login" };
        text(user, key)
    }

    /// `/projects/<path>` or `/repos/<owner>/<repo>`.
    fn project_path(&self, project: &str) -> String {
        if self.gitlab() {
            format!("/projects/{}", encode(project))
        } else {
            let parts: Vec<String> = project.split('/').map(encode).collect();
            format!("/repos/{}", parts.join("/"))
        }
    }

    fn issue_path(&self, key: &str, rest: &str) -> Result<String> {
        let (project, number) =
            tracker::issue(key).ok_or_else(|| anyhow!("`{key}` is not a ticket key"))?;
        Ok(format!(
            "{}/issues/{number}{rest}",
            self.project_path(project)
        ))
    }

    /// The issues of every project that match, newest change first.
    /// `me` limits them to open ones assigned to that person.
    async fn issues(&self, me: Option<&str>, words: Option<&str>) -> Result<(Vec<Summary>, bool)> {
        let size = PAGE.to_string();
        let mut query = vec![(
            if self.gitlab() { "per_page" } else { "limit" },
            size.as_str(),
        )];
        if self.gitlab() {
            query.extend([("order_by", "updated_at"), ("scope", "all")]);
            if let Some(me) = me {
                query.extend([("state", "opened"), ("assignee_username", me)]);
            }
            if let Some(words) = words {
                query.extend([("search", words), ("in", "title")]);
            }
        } else {
            query.push(("type", "issues"));
            match me {
                Some(me) => query.extend([("state", "open"), ("assigned_by", me)]),
                None => query.push(("state", "all")),
            }
            if let Some(words) = words {
                query.push(("q", words));
            }
        }
        let lists = try_join_all(self.projects.iter().map(|project| {
            let query = &query;
            async move {
                let path = format!("{}/issues", self.project_path(project));
                let rows = self.rows_of(&path, query).await;
                rows.map(|rows| (project, rows))
                    .map_err(|error| anyhow!("{project}: {error:#}"))
            }
        }))
        .await?;
        // A server may allow fewer rows than were asked for (Gitea: 50).
        let more = lists.iter().any(|(_, rows)| rows.len() >= 50);
        let mut found: Vec<Summary> = lists
            .iter()
            .flat_map(|(project, rows)| {
                rows.iter()
                    .filter_map(|row| self.summary(project, row))
                    .collect::<Vec<_>>()
            })
            .collect();
        super::newest_first(&mut found);
        Ok((found, more))
    }

    fn summary(&self, project: &str, issue: &Value) -> Option<Summary> {
        // Gitea's pull requests are issues too.
        if !issue["pull_request"].is_null() {
            return None;
        }
        let number = issue[if self.gitlab() { "iid" } else { "number" }].as_u64()?;
        let key = format!("{project}#{number}");
        let closed = issue["state"] == "closed";
        let people: Vec<String> = issue["assignees"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|user| self.login(user))
            .collect();
        Some(Summary {
            provider: self.on.id().into(),
            url: self.page(&key),
            key,
            title: text(issue, "title"),
            status: status(closed).into(),
            status_category: category(closed),
            issue_type: String::new(),
            priority: String::new(),
            assignee: people.join(", "),
            updated: text(issue, "updated_at"),
        })
    }

    async fn issue(&self, key: &str) -> Result<(Value, Summary)> {
        let missing = || {
            anyhow!(Missing(format!(
                "{} has no ticket {key}, or you cannot see it",
                self.on.label()
            )))
        };
        let issue = match self.read(&self.issue_path(key, "")?, &[]).await {
            Err(error) if error.is::<Missing>() => return Err(missing()),
            read => read?,
        };
        let project = key.rsplit_once('#').map(|(p, _)| p).unwrap_or_default();
        let summary = self.summary(project, &issue).ok_or_else(missing)?;
        Ok((issue, summary))
    }

    fn body(&self, issue: &Value) -> String {
        text(issue, if self.gitlab() { "description" } else { "body" })
    }

    /// The newest comments, oldest first, each with its author's login, and
    /// whether there are older ones.
    async fn comments(&self, key: &str) -> Result<(Vec<(Comment, String)>, bool)> {
        let size = PAGE.to_string();
        let mut rows = if self.gitlab() {
            let query = [
                ("activity_filter", "only_comments"),
                ("order_by", "created_at"),
                ("sort", "desc"),
                ("per_page", size.as_str()),
            ];
            let mut rows = self
                .rows_of(&self.issue_path(key, "/notes")?, &query)
                .await?;
            rows.reverse();
            rows
        } else {
            // All of them, oldest first.
            self.rows_of(&self.issue_path(key, "/comments")?, &[])
                .await?
        };
        let older = if self.gitlab() {
            rows.len() == PAGE
        } else {
            rows.len() > PAGE
        };
        rows.drain(..rows.len().saturating_sub(PAGE));
        let comments = rows
            .iter()
            .filter(|row| row["system"] != true)
            .map(|row| {
                let user = &row[if self.gitlab() { "author" } else { "user" }];
                let author = self.login(user);
                let comment = Comment {
                    id: row["id"]
                        .as_u64()
                        .map(|id| id.to_string())
                        .unwrap_or_default(),
                    author: author.clone(),
                    body: text(row, "body"),
                    created: text(row, "created_at"),
                };
                (comment, author)
            })
            .collect();
        Ok((comments, older))
    }

    /// Who last closed or reopened the issue.
    async fn last_move(&self, key: &str) -> Result<Option<LastMove>> {
        let events = if self.gitlab() {
            let path = self.issue_path(key, "/resource_state_events")?;
            self.rows_of(&path, &[("per_page", "100")]).await?
        } else {
            let path = self.issue_path(key, "/timeline")?;
            let mut events = Vec::new();
            for page in 1..=HISTORY_PAGES {
                let page = page.to_string();
                let query = [("limit", "50"), ("page", page.as_str())];
                // A page without a row is `null`.
                let rows = match self.read(&path, &query).await? {
                    Value::Array(rows) => rows,
                    _ => Vec::new(),
                };
                let last = rows.len() < 50;
                events.extend(rows);
                if last {
                    break;
                }
            }
            events
        };
        Ok(events.iter().rev().find_map(|event| {
            let what = event[if self.gitlab() { "state" } else { "type" }].as_str()?;
            let closed = match what {
                "closed" | "close" => true,
                "reopened" | "reopen" => false,
                _ => return None,
            };
            Some(LastMove {
                from: status(!closed).into(),
                to: status(closed).into(),
                by: self.login(&event["user"]),
            })
        }))
    }

    /// Who last changed the description, where the server keeps it: GitLab
    /// in a note of its own, Gitea nowhere the API shows.
    async fn described_by(&self, key: &str) -> Result<Option<String>> {
        if !self.gitlab() {
            return Ok(None);
        }
        let query = [
            ("activity_filter", "only_activity"),
            ("order_by", "created_at"),
            ("sort", "desc"),
            ("per_page", "50"),
        ];
        let notes = self
            .rows_of(&self.issue_path(key, "/notes")?, &query)
            .await?;
        Ok(notes
            .iter()
            .find(|note| {
                note["body"]
                    .as_str()
                    .is_some_and(|body| body.starts_with("changed the description"))
            })
            .map(|note| self.login(&note["author"])))
    }

    /// Text as the server is given it.
    fn text(&self, text: &str) -> String {
        if self.gitlab() {
            servers::plain(text)
        } else {
            text.to_owned()
        }
    }

    fn state(&self, close: bool) -> Value {
        match (self.gitlab(), close) {
            (true, true) => json!({"state_event": "close"}),
            (true, false) => json!({"state_event": "reopen"}),
            (false, true) => json!({"state": "closed"}),
            (false, false) => json!({"state": "open"}),
        }
    }

    /// Who a new issue is assigned to: its form's one field.
    async fn assignee(&self, answers: &Answers) -> Result<Option<Value>, Outcome> {
        if !assigned_to_me(self.on, answers)? {
            return Ok(None);
        }
        let me = self.me().await;
        me.map(Some).map_err(|error| unread(self.on, error))
    }
}

pub(super) fn no_repository(on: TrackerId, project: &str) -> String {
    format!(
        "{} has no repository {project}, or you cannot see it",
        on.label()
    )
}

pub(super) fn no_field(on: TrackerId, field: &str) -> Outcome {
    rejected(format!(
        "{} does not take the field {field} here",
        on.label()
    ))
}

/// Whether a new issue is to be the user's own: its form's one field.
pub(super) fn assigned_to_me(on: TrackerId, answers: &Answers) -> Result<bool, Outcome> {
    if let Some(unknown) = answers.keys().find(|id| *id != ASSIGNEE) {
        return Err(no_field(on, unknown));
    }
    let answer = match answers.get(ASSIGNEE) {
        None => "",
        Some(FieldAnswer::Text(text)) => text.trim(),
        Some(FieldAnswer::List(_)) => "?",
    };
    match answer {
        "" | "unassigned" => Ok(false),
        "me" => Ok(true),
        _ => Err(rejected("Assignee: must be me or unassigned")),
    }
}

/// The listed repositories whose name has `query` in it.
pub(super) fn listed(on: TrackerId, projects: &[String], query: &str) -> Vec<Project> {
    let needle = query.to_lowercase();
    projects
        .iter()
        .filter(|project| project.to_lowercase().contains(&needle))
        .map(|project| Project {
            key: project.clone(),
            name: format!("{} issues", on.label()),
        })
        .collect()
}

/// The type `wanted` (an id or a name) names, of the one there is.
pub(super) fn only_type(project: &str, wanted: &str) -> Result<IssueType> {
    let only = issue_type();
    if wanted != only.id && !wanted.eq_ignore_ascii_case(&only.name) {
        bail!(
            "{project} has no ticket type `{wanted}`; it has {}",
            only.name
        );
    }
    Ok(only)
}

fn message(body: &str) -> String {
    crate::services::workspace::pull_requests::http::message(body)
}

pub(super) fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

fn status(closed: bool) -> &'static str {
    if closed { "Closed" } else { "Open" }
}

pub(super) fn category(closed: bool) -> StatusCategory {
    if closed {
        StatusCategory::Done
    } else {
        StatusCategory::Todo
    }
}

pub(super) fn issue_type() -> IssueType {
    IssueType {
        id: ISSUE.into(),
        name: "Issue".into(),
        subtask: false,
    }
}

impl TicketProvider for Forge {
    fn id(&self) -> TrackerId {
        self.on
    }

    fn site(&self) -> &str {
        &self.site
    }

    fn writable(&self) -> Result<()> {
        Ok(())
    }

    async fn whoami(&self) -> Result<String> {
        Ok(self.login(&self.me().await?))
    }

    async fn mine(&self, limit: usize) -> Result<List> {
        let me = self.whoami().await?;
        let (tickets, more) = self.issues(Some(&me), None).await?;
        Ok(first(tickets, more, limit))
    }

    async fn look_up(&self, query: &Query, limit: usize) -> Result<List> {
        match query {
            Query::Key(key) => Ok(List {
                tickets: self.find(key).await?.into_iter().collect(),
                ..List::default()
            }),
            Query::Number(number) if !number.is_empty() => {
                let exact = self
                    .projects
                    .iter()
                    .map(|project| self.find_quietly(format!("{project}#{number}")));
                let exact = futures_util::future::join_all(exact).await;
                let mut tickets: Vec<Summary> = exact.into_iter().flatten().collect();
                let (recent, more) = match self.issues(None, None).await {
                    Ok(recent) => recent,
                    Err(error) if tickets.is_empty() => return Err(error),
                    Err(_) => Default::default(),
                };
                for ticket in recent {
                    let matches = ticket
                        .key
                        .rsplit_once('#')
                        .is_some_and(|(_, n)| n.starts_with(number.as_str()));
                    if matches && !tickets.iter().any(|t| t.key == ticket.key) {
                        tickets.push(ticket);
                    }
                }
                Ok(first(tickets, more, limit))
            }
            Query::Recent | Query::Number(_) => {
                let (tickets, more) = self.issues(None, None).await?;
                Ok(first(tickets, more, limit))
            }
            Query::Text(words) => {
                let (mut tickets, mut more) = self.issues(None, Some(words)).await?;
                if !self.gitlab() {
                    // Gitea looks for whole words, comments included. Titles
                    // are what is searched, and as they are being typed.
                    let (recent, others) = self.issues(None, None).await?;
                    more |= others;
                    for ticket in recent {
                        if !tickets.iter().any(|t| t.key == ticket.key) {
                            tickets.push(ticket);
                        }
                    }
                    let words = words.to_lowercase();
                    tickets.retain(|ticket| {
                        let title = ticket.title.to_lowercase();
                        words.split_whitespace().all(|word| title.contains(word))
                    });
                    super::newest_first(&mut tickets);
                }
                Ok(first(tickets, more, limit))
            }
        }
    }

    async fn find(&self, key: &str) -> Result<Option<Summary>> {
        match self.issue(key).await {
            Ok((_, summary)) => Ok(Some(summary)),
            Err(error) if error.is::<Missing>() => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn get(&self, key: &str) -> Result<Ticket> {
        // First: it says in words when there is no such ticket.
        let (issue, summary) = self.issue(key).await?;
        let (comments, older) = self.comments(key).await?;
        let author = &issue[if self.gitlab() { "author" } else { "user" }];
        Ok(Ticket {
            description: self.body(&issue),
            reporter: self.login(author),
            created: text(&issue, "created_at"),
            labels: issue["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|label| label.as_str().or(label["name"].as_str()))
                .map(str::to_owned)
                .collect(),
            comments: comments.into_iter().map(|(comment, _)| comment).collect(),
            comments_truncated: older,
            // GitLab's are links in the text.
            attachments: issue["assets"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|asset| Attachment {
                    id: asset["id"]
                        .as_u64()
                        .map(|id| id.to_string())
                        .unwrap_or_default(),
                    name: text(asset, "name"),
                    size: asset["size"].as_u64().unwrap_or_default(),
                    created: text(asset, "created_at"),
                    url: text(asset, "browser_download_url"),
                    downloadable: false,
                    ..Attachment::default()
                })
                .collect(),
            summary,
            ..Ticket::default()
        })
    }

    async fn moves(&self, key: &str) -> Result<Vec<Move>> {
        let (_, summary) = self.issue(key).await?;
        let closed = summary.status_category == StatusCategory::Done;
        let (id, name) = if closed {
            (REOPEN, "Reopen")
        } else {
            (CLOSE, "Close")
        };
        Ok(vec![Move {
            id: id.into(),
            name: name.into(),
            status: status(!closed).into(),
            status_category: category(!closed),
            fields: Vec::new(),
        }])
    }

    async fn projects(&self, query: &str) -> Result<(Vec<Project>, bool)> {
        Ok((listed(self.on, &self.projects, query), false))
    }

    async fn issue_types(&self, _: &str) -> Result<Vec<IssueType>> {
        Ok(vec![issue_type()])
    }

    async fn create_form(&self, project: &str, wanted: &str) -> Result<CreateForm> {
        let only = only_type(project, wanted)?;
        // Proves that it is there, before anything is written for it.
        if let Err(error) = self.read(&self.project_path(project), &[]).await {
            if error.is::<Missing>() {
                bail!(self.no_repository(project));
            }
            return Err(error);
        }
        Ok(CreateForm {
            project: project.to_owned(),
            issue_type: only,
            description: Presence::Optional,
            parent: Presence::Absent,
            fields: vec![Field {
                id: ASSIGNEE.into(),
                name: "Assignee".into(),
                kind: FieldKind::User,
                required: false,
                options: Vec::<Choice>::new(),
            }],
            url: self.on.project_page(&self.site, project),
        })
    }

    async fn rows(&self, keys: &[String]) -> Rows {
        let mut rows = Rows::default();
        // Collected first: a borrowing closure inside the stream is not
        // general enough for a `Send` future.
        let reads: Vec<_> = keys
            .iter()
            .map(|key| async move { (key, self.find(key).await) })
            .collect();
        let mut reads = stream::iter(reads).buffered(4);
        while let Some((key, found)) = reads.next().await {
            match found {
                Ok(Some(found)) => {
                    rows.found.insert(key.clone(), found);
                }
                Ok(None) => rows.missing.push(key.clone()),
                Err(error) => {
                    rows.stopped = Some(error);
                    break;
                }
            }
        }
        rows
    }

    async fn detail(&self, key: &str) -> Result<(Detail, Vec<Vec<String>>)> {
        // The row first: what is added while the rest is read moves
        // `updated` on, and is read again.
        let (issue, summary) = self.issue(key).await?;
        let ((comments, older), moved, described_by) = tokio::try_join!(
            self.comments(key),
            self.last_move(key),
            self.described_by(key)
        )?;
        let (comments, authors) = comments
            .into_iter()
            .map(|(comment, author)| (Remark::new(comment), vec![author]))
            .unzip();
        let detail = Detail {
            summary,
            description: self.body(&issue),
            described_by,
            moved,
            comments,
            older,
            read_at: 0,
        };
        Ok((detail, authors))
    }

    async fn my_ids(&self) -> Result<Vec<String>> {
        Ok(vec![self.whoami().await?])
    }

    async fn prepare(&self, write: &Write) -> Result<Prepared, Outcome> {
        let url = write.page(self.on, &self.site);
        let at = |key: &str, rest: &str| {
            self.issue_path(key, rest)
                .map_err(|error| rejected(error.to_string()))
        };
        match write {
            Write::Comment { key, body } => {
                let text = self.text(body);
                let rest = if self.gitlab() { "/notes" } else { "/comments" };
                Ok(Prepared {
                    method: Method::POST,
                    path: at(key, rest)?,
                    body: json!({"body": text}),
                    effect: Effect::Comment {
                        key: key.clone(),
                        text,
                    },
                    url,
                })
            }
            Write::Transition {
                key,
                transition_id,
                fields,
            } => {
                let moves = self
                    .moves(key)
                    .await
                    .map_err(|error| unread(self.on, error))?;
                let Some(chosen) = moves.into_iter().find(|m| m.id == *transition_id) else {
                    return Err(no_such_move(self.on, key));
                };
                if let Some(field) = fields.keys().next() {
                    return Err(no_field(self.on, field));
                }
                Ok(Prepared {
                    method: if self.gitlab() {
                        Method::PUT
                    } else {
                        Method::PATCH
                    },
                    path: at(key, "")?,
                    body: self.state(chosen.id == CLOSE),
                    effect: Effect::Move {
                        key: key.clone(),
                        status: chosen.status,
                    },
                    url,
                })
            }
            Write::Create {
                project,
                issue_type,
                title,
                description,
                parent,
                fields,
            } => {
                self.create_form(project, issue_type)
                    .await
                    .map_err(|error| unread(self.on, error))?;
                if parent.is_some() {
                    return Err(rejected(format!("An issue in {project} takes no parent.")));
                }
                let mut body = json!({"title": title});
                if !description.is_empty() {
                    let key = if self.gitlab() { "description" } else { "body" };
                    body[key] = json!(self.text(description));
                }
                if let Some(me) = self.assignee(fields).await? {
                    if self.gitlab() {
                        body["assignee_ids"] = json!([me["id"]]);
                    } else {
                        body["assignees"] = json!([self.login(&me)]);
                    }
                }
                Ok(Prepared {
                    method: Method::POST,
                    path: format!("{}/issues", self.project_path(project)),
                    body,
                    effect: Effect::Create {
                        project: project.clone(),
                    },
                    url,
                })
            }
        }
    }

    fn request(
        &self,
        client: &reqwest::Client,
        prepared: &Prepared,
    ) -> Result<reqwest::RequestBuilder> {
        Ok(client
            .request(prepared.method.clone(), self.api(&prepared.path))
            .bearer_auth(&self.token)
            .header("Accept", "application/json"))
    }

    fn created(&self, project: &str, answer: &Value) -> Option<String> {
        let number = answer[if self.gitlab() { "iid" } else { "number" }].as_u64()?;
        tracker::key(&format!("{project}#{number}")).ok()
    }

    fn error_message(&self, body: &str) -> String {
        message(body)
    }

    fn bad_token(&self) -> String {
        format!(
            "{} refused the token; check gitServers.{}.tokenFile ({} in the hub's environment goes first)",
            self.on.label(),
            self.on.id(),
            servers::variable(kind(self.on))
        )
    }
}

impl Forge {
    async fn find_quietly(&self, key: String) -> Option<Summary> {
        self.find(&key).await.ok().flatten()
    }
}

pub(super) fn first(mut tickets: Vec<Summary>, more: bool, limit: usize) -> List {
    let truncated = more || tickets.len() > limit;
    tickets.truncate(limit);
    List {
        tickets,
        truncated,
        ..List::default()
    }
}
