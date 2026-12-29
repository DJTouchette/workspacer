//! The issues of repositories on GitHub or a GitHub Enterprise server, as
//! tickets.
//!
//! ```yaml
//! tickets:
//!   github:
//!     projects: [owner/repo]
//!     site: https://github.acme.com   # GitHub Enterprise only
//! ```
//!
//! The sign-in is the one pull requests use (`gh`, see
//! `pull_requests::credentials`); `projects` says whose issues are tickets,
//! and only those are ever read or changed.
//!
//! Reads go through GraphQL: its lists hold issues alone, where REST's hold
//! pull requests too, and one request answers for every repository. Changes
//! go through REST, whose status says what became of them.
use super::{
    changes::{Detail, Move as LastMove, Remark, Rows},
    forge::{self, ASSIGNEE, category, first, issue_type, text},
    forms::{CreateForm, Field, FieldKind, IssueType, Move, Presence, Project},
    model::{Comment, List, StatusCategory, Summary, Ticket},
    tracker::{self, Query, Throttled, TicketProvider, TrackerId},
    write::{Effect, Outcome, Prepared, Write, no_such_move, rejected, unread},
};
use crate::services::workspace::{
    pull_requests::{
        PrQuery,
        credentials::{Auth, Credentials},
        github::{graphql_url, rest_url},
        http,
        remote::{Kind, encode},
    },
    servers,
};
use anyhow::{Result, anyhow, bail};
use reqwest::Method;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, PoisonError};

/// Issues read of one repository's list.
const PAGE: usize = 50;
/// Single issues one request asks for.
const TOGETHER: usize = 50;
const CLOSE: &str = "1";
const REOPEN: &str = "2";
const NOT_PLANNED: &str = "3";

const ROW: &str = "number title state stateReason updatedAt repository{nameWithOwner} assignees(first:10){nodes{login}}";
const COMMENTS: &str = "comments(last:100){pageInfo{hasPreviousPage} nodes{url body createdAt isMinimized author{login}}}";

pub(crate) struct Github {
    pub(super) client: reqwest::Client,
    pub(super) credentials: Arc<Credentials>,
    /// As [`servers::Server::host`] spells it.
    pub(super) host: String,
    pub(super) site: String,
    pub(super) projects: Vec<String>,
    /// The sign-in the last read went through with, for the write after it.
    pub(super) auth: Mutex<Auth>,
}

/// A GraphQL answer: what it has, and why the rest is missing.
struct Reply {
    data: Value,
    errors: Vec<Value>,
}

impl Reply {
    /// The first error about the part named `alias`; of what lies in it too.
    fn error(&self, alias: &str) -> Option<&Value> {
        self.errors.iter().find(|error| error["path"][0] == alias)
    }
}

/// Issues of several repositories, and which of those could not be read.
#[derive(Default)]
struct Found {
    tickets: Vec<Summary>,
    more: bool,
    problems: Vec<String>,
    /// Projects listed by a name they no longer have, with the one they do.
    renamed: Vec<(String, String)>,
}

/// One issue as it was read.
struct Issue {
    node: Value,
    summary: Summary,
    /// The repository's name now, which a renamed one's old name leads to.
    repository: String,
}

enum Read {
    Issue(Box<Issue>),
    /// It does not exist, or GitHub does not say that it does.
    Missing,
    /// GitHub says why it does not show it.
    Refused(anyhow::Error),
    Failed(anyhow::Error),
}

fn problem(error: &Value) -> &str {
    error["message"].as_str().unwrap_or("request failed")
}

/// Whether GitHub refuses for its limits. Its GraphQL errors have been called
/// `RATE_LIMITED` and `RATE_LIMIT`, and the secondary limits have no type.
fn limited(error: &Value) -> bool {
    let kind = error["type"].as_str().unwrap_or_default();
    kind.starts_with("RATE_LIMIT") || problem(error).to_lowercase().contains("rate limit")
}

fn login(user: &Value) -> String {
    // Who deleted their account is null.
    user["login"].as_str().unwrap_or("ghost").to_owned()
}

fn nodes(connection: &Value) -> impl DoubleEndedIterator<Item = &Value> {
    let nodes = connection["nodes"].as_array().into_iter().flatten();
    nodes.filter(|node| !node.is_null())
}

/// The status an issue shows. GitHub's closed ones say why.
fn status(issue: &Value) -> &'static str {
    match (issue["state"].as_str(), issue["stateReason"].as_str()) {
        (Some("CLOSED"), Some("NOT_PLANNED")) => "Closed as not planned",
        (Some("CLOSED"), Some("DUPLICATE")) => "Closed as duplicate",
        (Some("CLOSED"), _) => "Closed",
        _ => "Open",
    }
}

/// `owner/repo` as the variables `o<n>` and `n<n>`.
fn name_variables(variables: &mut Value, n: usize, project: &str) {
    let (owner, name) = project.split_once('/').unwrap_or_default();
    variables[format!("o{n}")] = json!(owner);
    variables[format!("n{n}")] = json!(name);
}

/// A query of `parts`, each of which is about one repository (or issue) and
/// takes the variables `declared` names for its number.
fn together(count: usize, declared: fn(usize) -> String, part: impl Fn(usize) -> String) -> String {
    let variables: Vec<String> = (0..count).map(declared).collect();
    let parts: Vec<String> = (0..count).map(part).collect();
    format!("query({}){{{}}}", variables.join(","), parts.join(" "))
}

impl Github {
    /// The sign-in, `gh`'s answer kept for a while by [`Credentials`].
    async fn sign_in(&self) -> Result<Auth> {
        let auth = self.credentials.get(Kind::Github, &self.host).await?;
        *self.auth.lock().unwrap_or_else(PoisonError::into_inner) = auth.clone();
        Ok(auth)
    }

    async fn ask(&self, query: &str, variables: Value) -> Result<Reply> {
        let url = graphql_url(&self.host);
        let body = json!({"query": query, "variables": variables});
        let mut signed_in_again = false;
        let answer = loop {
            let auth = self.sign_in().await?.header();
            let answer = tracker::read(TrackerId::Github, || {
                self.client
                    .post(&url)
                    .header("Authorization", &auth)
                    .json(&body)
            })
            .await?;
            if answer.status != 401 {
                break answer;
            }
            self.credentials.forget(Kind::Github, &self.host);
            if signed_in_again {
                bail!(self.bad_token());
            }
            signed_in_again = true;
        };
        if !answer.status.is_success() {
            bail!(
                "GitHub returned {}: {}",
                answer.status,
                http::message(&answer.body)
            );
        }
        let mut reply: Value = serde_json::from_str(&answer.body)
            .map_err(|_| anyhow!("GitHub returned a response that is not JSON"))?;
        let errors = match reply["errors"].take() {
            Value::Array(errors) => errors,
            _ => Vec::new(),
        };
        if errors.iter().any(limited) {
            return Err(anyhow!(Throttled {
                by: TrackerId::Github,
                wait: answer.retry_after,
            }));
        }
        let data = reply["data"].take();
        // An error that names no part of the answer is about the question.
        let whole = errors.iter().find(|e| !e["path"][0].is_string());
        if let Some(error) = whole.or(errors.first().filter(|_| !data.is_object())) {
            bail!("GitHub: {}", problem(error));
        }
        Ok(Reply { data, errors })
    }

    fn no_repository(&self, project: &str) -> String {
        forge::no_repository(TrackerId::Github, project)
    }

    /// `fields` of each listed repository, or what is wrong with it.
    async fn repositories(
        &self,
        projects: &[String],
        fields: &str,
    ) -> Result<Vec<(String, Result<Value, String>)>> {
        let query = together(
            projects.len(),
            |n| format!("$o{n}:String!,$n{n}:String!"),
            |n| format!("r{n}:repository(owner:$o{n},name:$n{n}){{nameWithOwner {fields}}}"),
        );
        let mut variables = json!({});
        for (n, project) in projects.iter().enumerate() {
            name_variables(&mut variables, n, project);
        }
        let mut reply = self.ask(&query, variables).await?;
        Ok(projects
            .iter()
            .enumerate()
            .map(|(n, project)| {
                let alias = format!("r{n}");
                // One it has only a part of counts as not read: a missing
                // list is not an empty one.
                let read = match (reply.data[&alias].take(), reply.error(&alias)) {
                    (_, Some(error)) if error["type"] != "NOT_FOUND" => {
                        Err(format!("{project}: {}", problem(error)))
                    }
                    (Value::Null, _) | (_, Some(_)) => Err(self.no_repository(project)),
                    (repository, None) => Ok(repository),
                };
                (project.clone(), read)
            })
            .collect())
    }

    /// The newest issues of every project; with `me`, the open ones assigned
    /// to that person.
    async fn newest(&self, me: Option<&str>) -> Result<Found> {
        let filter = match me {
            // JSON's strings are GraphQL's.
            Some(me) => format!(",filterBy:{{states:OPEN,assignee:{}}}", json!(me)),
            None => String::new(),
        };
        let fields = format!(
            "issues(first:{PAGE},orderBy:{{field:UPDATED_AT,direction:DESC}}{filter}){{pageInfo{{hasNextPage}} nodes{{{ROW}}}}}"
        );
        let mut found = Found::default();
        for (project, repository) in self.repositories(&self.projects, &fields).await? {
            match repository {
                Ok(repository) => {
                    let name = text(&repository, "nameWithOwner");
                    if !name.eq_ignore_ascii_case(&project) {
                        found.renamed.push((project.clone(), name));
                    }
                    let issues = &repository["issues"];
                    found.more |= issues["pageInfo"]["hasNextPage"] == true;
                    let rows = nodes(issues).filter_map(|issue| self.summary(&project, issue));
                    found.tickets.extend(rows);
                }
                Err(problem) => found.problems.push(problem),
            }
        }
        if found.problems.len() == self.projects.len() {
            bail!(found.problems.join("; "));
        }
        Ok(found)
    }

    /// Issues whose title has `words`, as GitHub's search finds them, in
    /// `projects`: each as it is listed, and its name on GitHub.
    async fn titled(&self, words: &str, projects: &[(String, String)]) -> Result<Found> {
        // Nothing in them can widen the search past the repository.
        let PrQuery::Text(words) = PrQuery::parse(words) else {
            return Ok(Found::default());
        };
        let query = together(
            projects.len(),
            |n| format!("$q{n}:String!"),
            // One search each: several `repo:` mean any of them on some
            // servers and all of them on others.
            |n| {
                format!(
                    "s{n}:search(query:$q{n},type:ISSUE,first:{PAGE}){{pageInfo{{hasNextPage}} nodes{{...on Issue{{{ROW}}}}}}}"
                )
            },
        );
        let mut variables = json!({});
        for (n, (_, name)) in projects.iter().enumerate() {
            variables[format!("q{n}")] = json!(format!(
                "repo:{name} is:issue sort:updated-desc in:title {words}"
            ));
        }
        let reply = self.ask(&query, variables).await?;
        let mut found = Found::default();
        for (n, (project, name)) in projects.iter().enumerate() {
            let alias = format!("s{n}");
            if let Some(error) = reply.error(&alias) {
                found
                    .problems
                    .push(format!("{project}: {}", problem(error)));
            }
            let issues = &reply.data[&alias];
            found.more |= issues["pageInfo"]["hasNextPage"] == true;
            found.tickets.extend(
                nodes(issues)
                    // Whatever the search matched, only this repository's.
                    .filter(|issue| {
                        issue["repository"]["nameWithOwner"]
                            .as_str()
                            .is_some_and(|its| its.eq_ignore_ascii_case(name))
                    })
                    .filter_map(|issue| self.summary(project, issue)),
            );
        }
        Ok(found)
    }

    fn summary(&self, project: &str, issue: &Value) -> Option<Summary> {
        let key = format!("{project}#{}", issue["number"].as_u64()?);
        let people: Vec<String> = nodes(&issue["assignees"]).map(login).collect();
        Some(Summary {
            provider: self.id().id().into(),
            url: self.page(&key),
            key,
            title: text(issue, "title"),
            status: status(issue).into(),
            status_category: category(issue["state"] == "CLOSED"),
            assignee: people.join(", "),
            updated: text(issue, "updatedAt"),
            ..Summary::default()
        })
    }

    /// `fields` of single issues, in the order of `keys` (at most
    /// [`TOGETHER`]).
    async fn issues(&self, keys: &[String], fields: &str) -> Result<Vec<Read>> {
        let mut variables = json!({});
        // GitHub numbers issues in 32 bits; a longer number is none's.
        let mut asked: Vec<Option<(usize, &str, u64)>> = Vec::new();
        let mut count = 0;
        for key in keys {
            let issue = tracker::issue(key).and_then(|(project, number)| {
                let number = number.parse::<i32>().ok()?;
                Some((project, u64::try_from(number).ok()?))
            });
            asked.push(issue.map(|(project, number)| {
                name_variables(&mut variables, count, project);
                variables[format!("i{count}")] = json!(number);
                count += 1;
                (count - 1, project, number)
            }));
        }
        if count == 0 {
            return Ok(keys.iter().map(|_| Read::Missing).collect());
        }
        let query = together(
            count,
            |n| format!("$o{n}:String!,$n{n}:String!,$i{n}:Int!"),
            |n| {
                format!(
                    "r{n}:repository(owner:$o{n},name:$n{n}){{nameWithOwner issue(number:$i{n}){{{fields}}}}}"
                )
            },
        );
        let mut reply = self.ask(&query, variables).await?;
        Ok(asked
            .into_iter()
            .map(|asked| {
                let Some((n, project, number)) = asked else {
                    return Read::Missing;
                };
                let alias = format!("r{n}");
                let mut repository = reply.data[&alias].take();
                let node = repository["issue"].take();
                if let Some(error) = reply.error(&alias) {
                    let why = anyhow!("GitHub: {}", problem(error));
                    return match error["type"].as_str() {
                        Some("NOT_FOUND") => Read::Missing,
                        Some("FORBIDDEN") => Read::Refused(why),
                        _ => Read::Failed(why),
                    };
                }
                if node.is_null() {
                    return Read::Missing;
                }
                // One that was moved away answers from where it is now, which
                // is no repository the user listed.
                let here = repository["nameWithOwner"].as_str().unwrap_or_default();
                if node["number"].as_u64() != Some(number)
                    || node["repository"]["nameWithOwner"].as_str() != Some(here)
                {
                    return Read::Missing;
                }
                match self.summary(project, &node) {
                    Some(summary) => Read::Issue(Box::new(Issue {
                        repository: here.to_owned(),
                        node,
                        summary,
                    })),
                    None => Read::Missing,
                }
            })
            .collect())
    }

    /// `None` when there is no such issue, or the user cannot see it.
    async fn seek(&self, key: &str, fields: &str) -> Result<Option<Issue>> {
        match self.issues(&[key.to_owned()], fields).await?.pop() {
            Some(Read::Issue(issue)) => Ok(Some(*issue)),
            Some(Read::Refused(error) | Read::Failed(error)) => Err(error),
            _ => Ok(None),
        }
    }

    async fn issue(&self, key: &str, fields: &str) -> Result<Issue> {
        self.seek(key, fields)
            .await?
            .ok_or_else(|| anyhow!("GitHub has no ticket {key}, or you cannot see it"))
    }

    /// The newest comments, oldest first, and whether there are older ones.
    /// One that was hidden (as spam, say) is left out.
    fn comments(issue: &Value) -> (Vec<Comment>, bool) {
        let connection = &issue["comments"];
        let comments = nodes(connection)
            .filter(|comment| comment["isMinimized"] != true)
            .map(|comment| Comment {
                // As REST names it, which GraphQL's own number is too small
                // for.
                id: comment["url"]
                    .as_str()
                    .and_then(|url| url.rsplit_once("#issuecomment-"))
                    .map(|(_, id)| id.to_owned())
                    .unwrap_or_default(),
                author: login(&comment["author"]),
                body: text(comment, "body"),
                created: text(comment, "createdAt"),
            })
            .collect();
        (comments, connection["pageInfo"]["hasPreviousPage"] == true)
    }

    /// What a new issue in `project` needs to know of it.
    async fn repository(&self, project: &str) -> Result<Value> {
        let fields = "hasIssuesEnabled isArchived viewerPermission";
        let projects = [project.to_owned()];
        let repository = self
            .repositories(&projects, fields)
            .await?
            .pop()
            .map(|(_, repository)| repository);
        let repository = match repository {
            Some(Ok(repository)) => repository,
            Some(Err(problem)) => bail!(problem),
            None => bail!(self.no_repository(project)),
        };
        if let Some(problem) = closed(project, &repository) {
            bail!(problem);
        }
        Ok(repository)
    }

    /// Which of the listed repositories cannot be read, and why.
    pub(super) async fn unreadable(&self) -> Vec<String> {
        // None of what the settings list may be a repository.
        if self.projects.is_empty() {
            return Vec::new();
        }
        let fields = "hasIssuesEnabled isArchived issues(first:1){totalCount}";
        match self.repositories(&self.projects, fields).await {
            Ok(repositories) => repositories
                .into_iter()
                .filter_map(|(project, repository)| match repository {
                    Ok(repository) => closed(&project, &repository),
                    Err(problem) => Some(problem),
                })
                .collect(),
            Err(error) => vec![format!("{error:#}")],
        }
    }

    fn repo_path(repository: &str) -> String {
        let parts: Vec<String> = repository.split('/').map(encode).collect();
        format!("/repos/{}", parts.join("/"))
    }
}

/// Why a repository takes no new issues.
fn closed(project: &str, repository: &Value) -> Option<String> {
    if repository["isArchived"] == true {
        Some(format!(
            "{project} is archived: its issues can only be read"
        ))
    } else if repository["hasIssuesEnabled"] == false {
        Some(format!("Issues are turned off in {project}"))
    } else {
        None
    }
}

impl Found {
    fn list(mut self, limit: usize) -> List {
        super::newest_first(&mut self.tickets);
        self.listed(limit)
    }

    /// In the order they are in.
    fn listed(self, limit: usize) -> List {
        List {
            problem: (!self.problems.is_empty()).then(|| self.problems.join("; ")),
            ..first(self.tickets, self.more, limit)
        }
    }
}

impl TicketProvider for Github {
    fn id(&self) -> TrackerId {
        TrackerId::Github
    }

    fn site(&self) -> &str {
        &self.site
    }

    fn writable(&self) -> Result<()> {
        Ok(())
    }

    async fn whoami(&self) -> Result<String> {
        let reply = self.ask("{viewer{login}}", json!({})).await?;
        match reply.data["viewer"]["login"].as_str() {
            Some(login) => Ok(login.to_owned()),
            None => bail!("GitHub did not say who is signed in"),
        }
    }

    async fn mine(&self, limit: usize) -> Result<List> {
        let me = self.whoami().await?;
        Ok(self.newest(Some(&me)).await?.list(limit))
    }

    async fn look_up(&self, query: &Query, limit: usize) -> Result<List> {
        match query {
            Query::Key(key) => Ok(List {
                tickets: self.find(key).await?.into_iter().collect(),
                ..List::default()
            }),
            Query::Number(number) if !number.is_empty() => {
                let keys: Vec<String> = self
                    .projects
                    .iter()
                    .map(|project| format!("{project}#{number}"))
                    .collect();
                let (exact, recent) = tokio::join!(self.issues(&keys, ROW), self.newest(None));
                let tickets: Vec<Summary> = exact
                    .into_iter()
                    .flatten()
                    .filter_map(|read| match read {
                        Read::Issue(issue) => Some(issue.summary),
                        _ => None,
                    })
                    .collect();
                let mut found = match recent {
                    Err(error) if tickets.is_empty() => return Err(error),
                    recent => recent.unwrap_or_default(),
                };
                super::newest_first(&mut found.tickets);
                found.tickets.retain(|ticket| {
                    let known = tickets.iter().any(|t| t.key == ticket.key);
                    let (_, n) = ticket.key.rsplit_once('#').unwrap_or_default();
                    !known && n.starts_with(number.as_str())
                });
                // The exact ones first.
                found.tickets.splice(0..0, tickets);
                Ok(found.listed(limit))
            }
            Query::Recent | Query::Number(_) => Ok(self.newest(None).await?.list(limit)),
            Query::Text(words) => {
                // GitHub finds whole words; a title is found as it is typed
                // among the recent ones.
                let listed: Vec<_> = self
                    .projects
                    .iter()
                    .map(|project| (project.clone(), project.clone()))
                    .collect();
                let (mut titled, recent) =
                    tokio::join!(self.titled(words, &listed), self.newest(None));
                let mut found = recent?;
                // The search knows a repository only by the name it has now.
                if !found.renamed.is_empty() {
                    let again = self.titled(words, &found.renamed).await;
                    if let Ok(titled) = &mut titled {
                        // What the first search said of them was about names
                        // they do not have.
                        titled.problems.retain(|problem| {
                            !found
                                .renamed
                                .iter()
                                .any(|(project, _)| problem.starts_with(&format!("{project}: ")))
                        });
                        match again {
                            Ok(again) => {
                                titled.more |= again.more;
                                titled.tickets.extend(again.tickets);
                                titled.problems.extend(again.problems);
                            }
                            Err(error) => titled.problems.push(format!("{error:#}")),
                        }
                    }
                }
                let typed = words.to_lowercase();
                found.tickets.retain(|ticket| {
                    let title = ticket.title.to_lowercase();
                    typed.split_whitespace().all(|word| title.contains(word))
                });
                match titled {
                    Ok(titled) => {
                        found.more |= titled.more;
                        // The recent ones say it for the same repository.
                        if found.problems.is_empty() {
                            found.problems = titled.problems;
                        }
                        for ticket in titled.tickets {
                            if !found.tickets.iter().any(|t| t.key == ticket.key) {
                                found.tickets.push(ticket);
                            }
                        }
                    }
                    Err(error) => found
                        .problems
                        .push(format!("Only recent issues were searched: {error:#}")),
                }
                Ok(found.list(limit))
            }
        }
    }

    async fn find(&self, key: &str) -> Result<Option<Summary>> {
        Ok(self.seek(key, ROW).await?.map(|issue| issue.summary))
    }

    async fn get(&self, key: &str) -> Result<Ticket> {
        let fields = format!(
            "{ROW} body createdAt author{{login}} labels(first:50){{nodes{{name}}}} {COMMENTS}"
        );
        let Issue { node, summary, .. } = self.issue(key, &fields).await?;
        let (comments, comments_truncated) = Self::comments(&node);
        Ok(Ticket {
            description: text(&node, "body"),
            reporter: login(&node["author"]),
            created: text(&node, "createdAt"),
            labels: nodes(&node["labels"])
                .map(|label| text(label, "name"))
                .collect(),
            comments,
            comments_truncated,
            summary,
            ..Ticket::default()
        })
    }

    async fn moves(&self, key: &str) -> Result<Vec<Move>> {
        let Issue { summary, .. } = self.issue(key, ROW).await?;
        let to = |id: &str, name: &str, status: &str, closed: bool| Move {
            id: id.into(),
            name: name.into(),
            status: status.into(),
            status_category: category(closed),
            fields: Vec::new(),
        };
        Ok(if summary.status_category == StatusCategory::Done {
            vec![to(REOPEN, "Reopen", "Open", false)]
        } else {
            vec![
                to(CLOSE, "Close", "Closed", true),
                to(
                    NOT_PLANNED,
                    "Close as not planned",
                    "Closed as not planned",
                    true,
                ),
            ]
        })
    }

    async fn projects(&self, query: &str) -> Result<(Vec<Project>, bool)> {
        Ok((forge::listed(self.id(), &self.projects, query), false))
    }

    async fn issue_types(&self, _: &str) -> Result<Vec<IssueType>> {
        Ok(vec![issue_type()])
    }

    async fn create_form(&self, project: &str, wanted: &str) -> Result<CreateForm> {
        let issue_type = forge::only_type(project, wanted)?;
        let repository = self.repository(project).await?;
        // GitHub drops an assignee without a word when the user may not
        // set one, so it is not asked for.
        let assigns = repository["viewerPermission"] != "READ";
        Ok(CreateForm {
            project: project.to_owned(),
            issue_type,
            description: Presence::Optional,
            parent: Presence::Absent,
            fields: assigns
                .then(|| Field {
                    id: ASSIGNEE.into(),
                    name: "Assignee".into(),
                    kind: FieldKind::User,
                    required: false,
                    options: Vec::new(),
                })
                .into_iter()
                .collect(),
            url: self.id().project_page(&self.site, project),
        })
    }

    async fn rows(&self, keys: &[String]) -> Rows {
        let mut rows = Rows::default();
        for keys in keys.chunks(TOGETHER) {
            let reads = match self.issues(keys, ROW).await {
                Ok(reads) => reads,
                Err(error) => {
                    rows.stopped = Some(error);
                    break;
                }
            };
            for (key, read) in keys.iter().zip(reads) {
                match read {
                    Read::Issue(issue) => {
                        rows.found.insert(key.clone(), issue.summary);
                    }
                    Read::Missing | Read::Refused(_) => rows.missing.push(key.clone()),
                    Read::Failed(error) => rows.stopped = Some(error),
                }
            }
        }
        rows
    }

    async fn detail(&self, key: &str) -> Result<(Detail, Vec<Vec<String>>)> {
        let fields = format!(
            "{ROW} body editor{{login}} {COMMENTS} timelineItems(last:2,itemTypes:[CLOSED_EVENT,REOPENED_EVENT]){{nodes{{__typename ...on ClosedEvent{{actor{{login}} stateReason}} ...on ReopenedEvent{{actor{{login}}}}}}}}"
        );
        let Issue { node, summary, .. } = self.issue(key, &fields).await?;
        let (comments, older) = Self::comments(&node);
        // An event as the status it led to.
        let led_to = |event: &Value| {
            let state = match event["__typename"].as_str() {
                Some("ClosedEvent") => "CLOSED",
                _ => "OPEN",
            };
            status(&json!({"state": state, "stateReason": event["stateReason"]}))
        };
        let mut events = nodes(&node["timelineItems"]).rev();
        let moved = events.next().map(|last| LastMove {
            from: events.next().map_or("Open", led_to).into(),
            to: led_to(last).into(),
            by: login(&last["actor"]),
        });
        let authors = comments.iter().map(|c| vec![c.author.clone()]).collect();
        let detail = Detail {
            summary,
            description: text(&node, "body"),
            described_by: node["editor"]["login"].as_str().map(str::to_owned),
            moved,
            comments: comments.into_iter().map(Remark::new).collect(),
            older,
            read_at: 0,
        };
        Ok((detail, authors))
    }

    async fn my_ids(&self) -> Result<Vec<String>> {
        Ok(vec![self.whoami().await?])
    }

    async fn prepare(&self, write: &Write) -> Result<Prepared, Outcome> {
        let url = write.page(self.id(), &self.site);
        let failed = |error| unread(TrackerId::Github, error);
        match write {
            Write::Comment { key, body } => {
                // GitHub comments on a pull request the same way, and an
                // issue may have moved to a repository that is not listed.
                let issue = self.issue(key, ROW).await.map_err(failed)?;
                Ok(Prepared {
                    method: Method::POST,
                    path: format!("{}/comments", issue.path()),
                    body: json!({"body": body}),
                    effect: Effect::Comment {
                        key: key.clone(),
                        text: body.clone(),
                    },
                    url,
                })
            }
            Write::Transition {
                key,
                transition_id,
                fields,
            } => {
                let issue = self.issue(key, ROW).await.map_err(failed)?;
                let closed = issue.summary.status_category == StatusCategory::Done;
                let (body, status) = match transition_id.as_str() {
                    CLOSE if !closed => (
                        json!({"state": "closed", "state_reason": "completed"}),
                        "Closed",
                    ),
                    NOT_PLANNED if !closed => (
                        json!({"state": "closed", "state_reason": "not_planned"}),
                        "Closed as not planned",
                    ),
                    REOPEN if closed => (json!({"state": "open"}), "Open"),
                    _ => return Err(no_such_move(self.id(), key)),
                };
                if let Some(field) = fields.keys().next() {
                    return Err(forge::no_field(self.id(), field));
                }
                Ok(Prepared {
                    method: Method::PATCH,
                    path: issue.path(),
                    body,
                    effect: Effect::Move {
                        key: key.clone(),
                        status: status.into(),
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
                forge::only_type(project, issue_type).map_err(failed)?;
                let repository = self.repository(project).await.map_err(failed)?;
                if parent.is_some() {
                    return Err(rejected(format!("An issue in {project} takes no parent.")));
                }
                let mut body = json!({"title": title});
                if !description.is_empty() {
                    body["body"] = json!(description);
                }
                if forge::assigned_to_me(self.id(), fields)? {
                    if repository["viewerPermission"] == "READ" {
                        return Err(rejected(format!(
                            "Assignee: you may not assign issues in {project}. Leave it unassigned."
                        )));
                    }
                    let me = self.whoami().await.map_err(failed)?;
                    body["assignees"] = json!([me]);
                }
                let name = repository["nameWithOwner"].as_str().unwrap_or(project);
                Ok(Prepared {
                    method: Method::POST,
                    path: format!("{}/issues", Self::repo_path(name)),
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
        let auth = self.auth.lock().unwrap_or_else(PoisonError::into_inner);
        let url = format!("{}{}", rest_url(&self.host), prepared.path);
        Ok(client
            .request(prepared.method.clone(), url)
            .header("Authorization", auth.header())
            .header("Accept", "application/vnd.github+json"))
    }

    fn created(&self, project: &str, answer: &Value) -> Option<String> {
        let number = answer["number"].as_u64()?;
        tracker::key(&format!("{project}#{number}")).ok()
    }

    /// "Validation Failed" alone says nothing: the reasons are beside it.
    fn error_message(&self, body: &str) -> String {
        let said = http::message(body);
        let answer: Value = serde_json::from_str(body).unwrap_or_default();
        let mut reasons: Vec<String> = Vec::new();
        for error in answer["errors"].as_array().into_iter().flatten() {
            let reason = match (error["message"].as_str(), error["field"].as_str()) {
                (Some(message), _) => message.to_owned(),
                (_, Some(field)) => format!("{field}: {}", text(error, "code")),
                _ => continue,
            };
            reasons.push(reason);
        }
        if reasons.is_empty() {
            said
        } else {
            format!("{said} ({})", reasons.join("; "))
        }
    }

    fn bad_token(&self) -> String {
        format!(
            "GitHub refused the sign-in; run `gh auth login --hostname {}` on the hub's machine",
            servers::base(&self.host)
                .trim_start_matches("https://")
                .trim_start_matches("http://")
        )
    }
}

impl Issue {
    /// Its address in the REST API.
    fn path(&self) -> String {
        format!(
            "{}/issues/{}",
            Github::repo_path(&self.repository),
            self.node["number"]
        )
    }
}
