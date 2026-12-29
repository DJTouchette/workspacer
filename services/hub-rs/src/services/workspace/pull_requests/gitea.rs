//! Gitea and Forgejo, on the user's own server or a public one, through
//! their REST API (v1).
//!
//! The conversation is the comments of the issue a pull request also is;
//! comments on lines belong to reviews, and those of one review on one line
//! are a thread, as Gitea's own page shows them. CI is the statuses on the
//! head commit, its own Actions included.
use super::{
    GitProvider, Head, HeadRef, Listed, NewPullRequest, NewReview, PrQuery, ReviewTarget,
    ReviewVerdict, Sent,
    credentials::Credentials,
    http,
    model::{
        Check, Checks, Comment, Mergeable, Outcome, PullRequest, Reading, Review, State, Thread,
        Threads, Verdict, decide,
    },
    remote::{Kind, PrRef, Repo, encode},
};
use crate::services::workspace::servers;
use anyhow::{Result, bail};
use futures_util::{StreamExt, TryStreamExt, stream};
use reqwest::Method;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

/// Gitea's own default for the most rows on one page.
const PAGE: usize = 50;
const MAX_PAGES: usize = 20;
/// The thread of comments that are on no line.
const CONVERSATION: &str = "conversation";
/// Inbox rows read in full (branches and CI); the rest show neither.
const INBOX_DETAILS: usize = 40;
/// How long Gitea is given to work out whether a pull request conflicts.
const CONFLICT_WAIT: Duration = Duration::from_secs(2);

pub(crate) struct Gitea {
    client: reqwest::Client,
    credentials: Arc<Credentials>,
    /// Tests point every host at a local server.
    base: Option<String>,
}

impl Gitea {
    pub(crate) fn new(credentials: Arc<Credentials>, base: Option<String>) -> Self {
        Self {
            client: http::client(),
            credentials,
            base,
        }
    }

    async fn send(
        &self,
        host: &str,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> Result<Value> {
        let base = self.base.clone().unwrap_or_else(|| servers::base(host));
        let url = format!("{base}/api/v1{path}");
        http::json(&self.credentials, Kind::Gitea, host, || {
            let request = self.client.request(method.clone(), &url).query(query);
            match &body {
                Some(body) => request.json(body),
                None => request,
            }
        })
        .await
    }

    async fn get(&self, host: &str, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        self.send(host, Method::GET, path, query, None).await
    }

    /// The whole diff as text; `None` when it is over `max` bytes.
    pub(super) async fn diff(&self, pr: &PrRef, max: usize) -> Result<Option<Vec<u8>>> {
        let host = &pr.repo.host;
        let base = self.base.clone().unwrap_or_else(|| servers::base(host));
        let url = format!("{base}/api/v1{}", pull(pr, ".diff"));
        http::bytes(&self.credentials, Kind::Gitea, host, max, || {
            self.client.get(&url)
        })
        .await
    }

    async fn post(&self, pr: &PrRef, rest: &str, body: Value) -> Result<Value> {
        let path = format!("{}{rest}", project(&pr.repo));
        self.send(&pr.repo.host, Method::POST, &path, &[], Some(body))
            .await
    }

    /// A list, page by page, and whether there was more than is read here.
    /// A server may allow fewer rows on a page than are asked for, so only
    /// an empty page is certainly the last.
    async fn list(
        &self,
        host: &str,
        path: &str,
        query: &[(&str, &str)],
        pages: usize,
    ) -> Result<(Vec<Value>, bool)> {
        let mut rows: Vec<Value> = Vec::new();
        let size = PAGE.to_string();
        let mut full = 0;
        for page in 1..=pages {
            let page = page.to_string();
            let mut query = query.to_vec();
            query.extend([("limit", size.as_str()), ("page", page.as_str())]);
            let Value::Array(found) = self.get(host, path, &query).await? else {
                bail!("Gitea did not return a list");
            };
            full = full.max(found.len());
            let last = found.is_empty() || found.len() < full;
            // The first page alone says little about the size of a page: a
            // short one is asked past only when it could be a full one.
            let short = page == "1" && found.len() < 10;
            rows.extend(found);
            if last || short {
                return Ok((rows, false));
            }
        }
        Ok((rows, true))
    }

    pub(super) async fn node(&self, pr: &PrRef) -> Result<Value> {
        self.get(&pr.repo.host, &pull(pr, ""), &[]).await
    }

    async fn checks(&self, repo: &Repo, commit: &str) -> Option<Checks> {
        let path = format!("{}/commits/{}/status", project(repo), encode(commit));
        let node = self.get(&repo.host, &path, &[("limit", "50")]).await.ok()?;
        let statuses = node["statuses"].as_array().cloned().unwrap_or_default();
        let total = node["total_count"].as_u64().unwrap_or_default() as usize;
        let checks = statuses.iter().map(check);
        Some(Checks::new(
            commit.to_owned(),
            checks,
            total > statuses.len(),
        ))
    }

    async fn reviews(&self, pr: &PrRef) -> Result<(Vec<Value>, bool)> {
        self.list(&pr.repo.host, &pull(pr, "/reviews"), &[], MAX_PAGES)
            .await
    }

    /// The pull request, its reviews already read.
    async fn details(
        &self,
        pr: &PrRef,
        reviews: Option<&(Vec<Value>, bool)>,
    ) -> Result<PullRequest> {
        let mut node = self.node(pr).await?;
        // `false` is also what it says of every draft, which leaves whether
        // that conflicts unknown, and while it is still being worked out
        // (after a push). That must not read as a conflict: ask once more.
        let says = node["state"] == "open" && node["draft"] != true;
        if says && node["mergeable"] == false {
            tokio::time::sleep(CONFLICT_WAIT).await;
            node = self.node(pr).await?;
        }
        let mut details = pull_request(&pr.repo, &node);
        details.body = Some(text(&node, "body"));
        if says {
            details.mergeable = node["mergeable"].as_bool().map(|clean| match clean {
                true => Mergeable::Clean,
                false => Mergeable::Conflicts,
            });
        }
        let commit = details.head_commit.clone().unwrap_or_default();
        details.checks = self.checks(&pr.repo, &commit).await;
        if let Some((reviews, truncated)) = reviews {
            let reviews: Vec<Review> = reviews.iter().filter_map(review).collect();
            details.review_decision = decide(&reviews);
            details.reviews = Some(reviews);
            details.reviews_truncated = *truncated;
        }
        Ok(details)
    }

    async fn discussion(&self, pr: &PrRef, reviews: &(Vec<Value>, bool)) -> Result<Threads> {
        let general = format!("{}/issues/{}/comments", project(&pr.repo), pr.number);
        let on_lines: Vec<_> = reviews
            .0
            .iter()
            .filter(|review| review["comments_count"].as_u64() != Some(0))
            .filter(|review| review["state"] != "PENDING")
            .filter_map(|review| review["id"].as_u64())
            .map(|id| async move {
                let path = pull(pr, &format!("/reviews/{id}/comments"));
                self.get(&pr.repo.host, &path, &[]).await
            })
            .collect();
        let (general, on_lines) = tokio::try_join!(
            self.get(&pr.repo.host, &general, &[]),
            stream::iter(on_lines).buffered(6).try_collect::<Vec<_>>(),
        )?;
        let mut threads: Vec<Thread> = Vec::new();
        let general: Vec<Comment> = general
            .as_array()
            .into_iter()
            .flatten()
            .map(comment)
            .collect();
        if !general.is_empty() {
            threads.push(Thread {
                id: CONVERSATION.into(),
                path: None,
                line: None,
                resolvable: false,
                resolved: false,
                outdated: false,
                comments: general,
            });
        }
        for comments in &on_lines {
            threads.extend(on_line(comments));
        }
        Ok(Threads {
            threads,
            truncated: reviews.1,
        })
    }

    /// Open pull requests in `repos` where the user is what `role` says.
    async fn open(&self, repos: &[Repo], role: &str) -> Result<(Vec<PullRequest>, bool)> {
        let host = &repos[0].host;
        let (nodes, more) = self
            .list(
                host,
                "/repos/issues/search",
                &[("type", "pulls"), ("state", "open"), (role, "true")],
                2,
            )
            .await?;
        let rows: Vec<_> = nodes
            .iter()
            .filter_map(|node| {
                let name = node["repository"]["full_name"].as_str()?;
                let repo = repos
                    .iter()
                    .find(|repo| repo.display().eq_ignore_ascii_case(name))?;
                Some((repo.clone(), from_issue(repo, node)))
            })
            .enumerate()
            .map(|(index, (repo, row))| async move {
                if index >= INBOX_DETAILS {
                    return row;
                }
                let pr = PrRef {
                    repo,
                    number: row.number,
                };
                let Ok(node) = self.node(&pr).await else {
                    return row;
                };
                let mut row = pull_request(&pr.repo, &node);
                if let Some(commit) = row.head_commit.clone() {
                    row.checks = self.checks(&pr.repo, &commit).await;
                }
                row
            })
            .collect();
        Ok((stream::iter(rows).buffered(4).collect().await, more))
    }
}

fn project(repo: &Repo) -> String {
    format!("/repos/{}/{}", encode(&repo.owner), encode(&repo.name))
}

fn pull(pr: &PrRef, rest: &str) -> String {
    format!("{}/pulls/{}{rest}", project(&pr.repo), pr.number)
}

impl GitProvider for Gitea {
    async fn pull_request(&self, pr: &PrRef) -> Result<PullRequest> {
        let reviews = self.reviews(pr).await.ok();
        self.details(pr, reviews.as_ref()).await
    }

    async fn read(&self, pr: &PrRef) -> Result<Reading> {
        let reviews = self.reviews(pr).await?;
        let (details, threads) = tokio::join!(
            self.details(pr, Some(&reviews)),
            self.discussion(pr, &reviews)
        );
        Ok(Reading {
            details: details.ok(),
            threads: threads?,
        })
    }

    async fn for_branch(&self, repo: &Repo, branch: &str) -> Result<Option<PullRequest>> {
        let path = format!("{}/pulls", project(repo));
        let (nodes, _) = self
            .list(&repo.host, &path, &[("state", "open")], MAX_PAGES)
            .await?;
        // A fork's branch of the same name is not this repository's.
        Ok(nodes
            .iter()
            .find(|node| {
                node["head"]["ref"].as_str() == Some(branch)
                    && node["head"]["repo_id"] == node["base"]["repo_id"]
            })
            .map(|node| pull_request(repo, node)))
    }

    async fn threads(&self, pr: &PrRef) -> Result<Threads> {
        let reviews = self.reviews(pr).await?;
        self.discussion(pr, &reviews).await
    }

    async fn reply(&self, pr: &PrRef, thread: &str, body: &str) -> Result<Comment> {
        if thread == CONVERSATION {
            return Ok(self.comment(pr, body).await?.1);
        }
        number(thread)?;
        let path = format!("/pulls/{}/comments/{thread}/replies", pr.number);
        let node = self.post(pr, &path, json!({"body": body})).await?;
        Ok(comment(&node))
    }

    async fn search(&self, repo: &Repo, query: &PrQuery, limit: usize) -> Result<Vec<PullRequest>> {
        let path = project(repo);
        // Pull requests are issues to Gitea's search.
        let mut params = vec![("type", "pulls"), ("state", "all"), ("limit", "50")];
        if matches!(query, PrQuery::Newest) {
            params[1].1 = "open";
        }
        if let PrQuery::Text(words) = query {
            params.push(("q", words));
        }
        let issues = format!("{path}/issues");
        let list = self.get(&repo.host, &issues, &params);
        let exact = async {
            match query {
                PrQuery::Number(number) => self
                    .get(&repo.host, &format!("{path}/pulls/{number}"), &[])
                    .await
                    .ok(),
                _ => None,
            }
        };
        let (list, exact) = tokio::join!(list, exact);
        let mut found: Vec<PullRequest> =
            exact.iter().map(|node| pull_request(repo, node)).collect();
        for node in list?.as_array().into_iter().flatten() {
            let pr = from_issue(repo, node);
            if query.matches(&pr) && !found.iter().any(|known| known.number == pr.number) {
                found.push(pr);
            }
        }
        found.truncate(limit);
        Ok(found)
    }

    async fn comment(&self, pr: &PrRef, body: &str) -> Result<(String, Comment)> {
        let path = format!("/issues/{}/comments", pr.number);
        let node = self.post(pr, &path, json!({"body": body})).await?;
        Ok((CONVERSATION.into(), comment(&node)))
    }

    async fn set_resolved(&self, pr: &PrRef, thread: &str, resolved: bool) -> Result<()> {
        number(thread)?;
        let what = if resolved { "resolve" } else { "unresolve" };
        self.post(pr, &format!("/pulls/comments/{thread}/{what}"), json!({}))
            .await?;
        Ok(())
    }

    async fn default_branch(&self, repo: &Repo) -> Result<Option<String>> {
        let node = self.get(&repo.host, &project(repo), &[]).await?;
        Ok(node["default_branch"]
            .as_str()
            .filter(|name| !name.is_empty())
            .map(str::to_owned))
    }

    async fn create(&self, repo: &Repo, request: &NewPullRequest<'_>) -> Result<PullRequest> {
        let body = json!({
            "head": request.head,
            "base": request.base,
            // Gitea knows a draft by its title.
            "title": if request.draft {
                format!("WIP: {}", request.title)
            } else {
                request.title.to_owned()
            },
            "body": request.body,
        });
        let path = format!("{}/pulls", project(repo));
        let node = self
            .send(&repo.host, Method::POST, &path, &[], Some(body))
            .await?;
        if !node["number"].is_u64() {
            bail!("Gitea did not return the new pull request");
        }
        Ok(pull_request(repo, &node))
    }

    async fn inbox(&self, repos: &[Repo]) -> Result<Listed> {
        let (review, mine) = tokio::try_join!(
            self.open(repos, "review_requested"),
            self.open(repos, "created"),
        )?;
        Ok(Listed {
            review: review.0,
            mine: mine.0,
            truncated: review.1 || mine.1,
            problem: None,
        })
    }

    async fn head(&self, pr: &PrRef) -> Result<Head> {
        Ok(Head {
            details: self.pull_request(pr).await?,
            // Gitea keeps every head there, a fork's included.
            from: HeadRef::Pull,
        })
    }

    async fn review_target(&self, pr: &PrRef) -> Result<ReviewTarget> {
        match self.node(pr).await?["head"]["sha"].as_str() {
            Some(head) => Ok(ReviewTarget {
                id: String::new(),
                head: head.to_owned(),
            }),
            None => bail!("Gitea did not say which commit is at its head"),
        }
    }

    async fn submit_review(
        &self,
        pr: &PrRef,
        target: &ReviewTarget,
        review: &NewReview<'_>,
    ) -> Result<Sent> {
        let comments: Vec<Value> = review.comments.iter().map(|c| c.gitea()).collect();
        let node = self
            .post(
                pr,
                &format!("/pulls/{}/reviews", pr.number),
                json!({
                    "event": match review.verdict {
                        ReviewVerdict::Approve => "APPROVED",
                        ReviewVerdict::RequestChanges => "REQUEST_CHANGES",
                        ReviewVerdict::Comment => "COMMENT",
                    },
                    "body": review.body,
                    "commit_id": target.head,
                    "comments": comments,
                }),
            )
            .await?;
        if !node["id"].is_u64() {
            return Err(http::unanswered("Gitea did not confirm the review"));
        }
        Ok(Sent::Whole)
    }
}

/// A comment's id goes into a path.
fn number(id: &str) -> Result<()> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        bail!("invalid Gitea thread id");
    }
    Ok(())
}

fn text(node: &Value, key: &str) -> String {
    node[key].as_str().unwrap_or_default().to_owned()
}

fn login(node: &Value) -> String {
    node["user"]["login"].as_str().unwrap_or("ghost").to_owned()
}

fn state(node: &Value, merged: bool, draft: bool) -> State {
    match node["state"].as_str() {
        _ if merged => State::Merged,
        Some("closed") => State::Closed,
        _ if draft => State::Draft,
        _ => State::Open,
    }
}

fn pull_request(repo: &Repo, node: &Value) -> PullRequest {
    let number = node["number"].as_u64().unwrap_or_default();
    PullRequest {
        provider: Kind::Gitea,
        url: repo.pull_request_url(number),
        repo: repo.display(),
        number,
        title: text(node, "title"),
        state: state(node, node["merged"] == true, node["draft"] == true),
        source_branch: text(&node["head"], "ref"),
        target_branch: text(&node["base"], "ref"),
        author: login(node),
        created_at: node["created_at"].as_str().map(str::to_owned),
        head_commit: node["head"]["sha"].as_str().map(str::to_owned),
        body: None,
        review_decision: None,
        reviews: None,
        reviews_truncated: false,
        checks: None,
        mergeable: None,
    }
}

/// A pull request as the issue search lists it: without its branches.
fn from_issue(repo: &Repo, node: &Value) -> PullRequest {
    let pull = &node["pull_request"];
    PullRequest {
        state: state(node, pull["merged"] == true, pull["draft"] == true),
        ..pull_request(repo, node)
    }
}

/// A submitted review; None for the user's own unsent one and for a request
/// to review, which Gitea lists beside them.
fn review(node: &Value) -> Option<Review> {
    let verdict = match node["state"].as_str()? {
        "APPROVED" | "REQUEST_CHANGES" if node["dismissed"] == true => Verdict::Dismissed,
        "APPROVED" => Verdict::Approved,
        "REQUEST_CHANGES" => Verdict::ChangesRequested,
        "COMMENT" => Verdict::Commented,
        _ => return None,
    };
    Some(Review {
        id: node["id"].as_u64()?.to_string(),
        author: login(node),
        verdict,
        body: text(node, "body"),
        submitted_at: node["submitted_at"].as_str().map(str::to_owned),
        url: node["html_url"].as_str().map(str::to_owned),
    })
}

fn check(node: &Value) -> (Check, Outcome) {
    let outcome = match node["status"].as_str() {
        Some("success" | "warning" | "skipped") => Outcome::Passed,
        Some("failure" | "error") => Outcome::Failed,
        _ => Outcome::Pending,
    };
    let check = Check {
        name: text(node, "context"),
        url: node["target_url"]
            .as_str()
            .filter(|url| !url.is_empty())
            .map(str::to_owned),
        id: None,
    };
    (check, outcome)
}

fn comment(node: &Value) -> Comment {
    Comment {
        id: node["id"]
            .as_u64()
            .map(|id| id.to_string())
            .unwrap_or_default(),
        author: login(node),
        body: text(node, "body"),
        created_at: node["created_at"].as_str().map(str::to_owned),
        url: node["html_url"].as_str().map(str::to_owned),
    }
}

/// One review's comments on lines, those on the same line together. A thread
/// goes by its first comment, which is the one Gitea resolves.
fn on_line(comments: &Value) -> Vec<Thread> {
    let mut threads: Vec<((String, u64, u64), Thread)> = Vec::new();
    for node in comments.as_array().into_iter().flatten() {
        let line = |key: &str| node[key].as_u64().unwrap_or_default();
        let place = (
            text(node, "path"),
            line("position"),
            line("original_position"),
        );
        let comment = comment(node);
        if let Some((_, thread)) = threads.iter_mut().find(|(at, _)| *at == place) {
            thread.comments.push(comment);
            continue;
        }
        let thread = Thread {
            id: comment.id.clone(),
            path: Some(place.0.clone()),
            line: Some(place.1.max(place.2)).filter(|line| *line > 0),
            resolvable: true,
            resolved: !node["resolver"].is_null(),
            outdated: false,
            comments: vec![comment],
        };
        threads.push((place, thread));
    }
    threads.into_iter().map(|(_, thread)| thread).collect()
}
