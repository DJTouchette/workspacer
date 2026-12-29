//! Gitea and Forgejo, on the user's own server or a public one, through
//! their REST API (v1).
//!
//! The conversation is the comments of the issue a pull request also is;
//! comments on lines belong to reviews, and those of one review on one line
//! are a thread, as Gitea's own page shows them. CI is the statuses on the
//! head commit, its own Actions included.
use super::{
    GitProvider, Head, HeadRef, Listed, MergeOrder, NewPullRequest, NewReview, PrQuery,
    ReviewTarget, ReviewVerdict, Sent,
    check_log::Log,
    credentials::Credentials,
    http,
    model::{
        Check, Checks, Comment, MergeMethod, MergeOptions, MergeState, Mergeable, Outcome,
        PullRequest, Reading, Review, Scheduled, State, Thread, Threads, Verdict, decide,
    },
    remote::{Kind, PrRef, Repo, encode},
};
use crate::services::workspace::servers;
use anyhow::{Result, anyhow, bail};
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

    /// The pull request. `mergeable: false` is also what Gitea says of every
    /// draft, which leaves whether that conflicts unknown, and while it is
    /// still working it out (after a push). That must not read as a conflict:
    /// it is asked once more.
    async fn settled(&self, pr: &PrRef) -> Result<Value> {
        let node = self.node(pr).await?;
        if says(&node) && node["mergeable"] == false {
            tokio::time::sleep(CONFLICT_WAIT).await;
            return self.node(pr).await;
        }
        Ok(node)
    }

    /// The statuses on `commit`, and whether there are more.
    async fn statuses(&self, repo: &Repo, commit: &str) -> Result<(Vec<Value>, bool)> {
        let path = format!("{}/commits/{}/status", project(repo), encode(commit));
        let mut statuses = Vec::new();
        for page in 1..=MAX_PAGES {
            let page = page.to_string();
            let query = [("limit", "50"), ("page", page.as_str())];
            let mut node = self.get(&repo.host, &path, &query).await?;
            let found = match node["statuses"].take() {
                Value::Array(found) => found,
                _ => Vec::new(),
            };
            // `total_count` is only how many this page has. As in `list`, a
            // very short first page is not asked past.
            let last = found.is_empty() || page == "1" && found.len() < 10;
            statuses.extend(found);
            if last {
                return Ok((statuses, false));
            }
        }
        Ok((statuses, true))
    }

    async fn checks(&self, repo: &Repo, commit: &str) -> Option<Checks> {
        let (statuses, more) = self.statuses(repo, commit).await.ok()?;
        let checks = statuses.iter().map(check);
        Some(Checks::new(commit.to_owned(), checks, more))
    }

    /// Who left the merge to Gitea, if somebody did. Only the conversation
    /// tells: the last of the entries about it stands.
    async fn scheduled(&self, pr: &PrRef) -> Option<Scheduled> {
        let path = format!("{}/issues/{}/timeline", project(&pr.repo), pr.number);
        let size = PAGE.to_string();
        let mut last = None;
        for page in 1..=MAX_PAGES {
            let page = page.to_string();
            let query = [("limit", size.as_str()), ("page", page.as_str())];
            let entries = self.get(&pr.repo.host, &path, &query).await.ok()?;
            // Entries are left out of a page after it is counted: only an
            // empty one is certainly past the last.
            let entries = entries.as_array().filter(|e| !e.is_empty()).cloned();
            let Some(entries) = entries else { break };
            for entry in entries {
                match entry["type"].as_str() {
                    Some("pull_scheduled_merge") => {
                        last = Some(Scheduled {
                            method: None,
                            by: login(&entry),
                        });
                    }
                    Some("pull_cancel_scheduled_merge") => last = None,
                    _ => {}
                }
            }
        }
        last
    }

    /// The failed job of `commit` that a check's id (`<run>-<job>`) means,
    /// and the path of its run. Those numbers are the ones in the address of
    /// the page; the API goes by others.
    async fn failed_job(&self, pr: &PrRef, id: &str, commit: &str) -> Result<(String, Value)> {
        let Some((run, job)) = id.split_once('-') else {
            bail!("invalid Gitea check id");
        };
        let host = &pr.repo.host;
        let runs = format!("{}/actions/runs", project(&pr.repo));
        let query = [("head_sha", commit), ("limit", "50")];
        let found = self.get(host, &runs, &query).await.map_err(|error| {
            // Forgejo, and Gitea before 1.25.
            match missing(&error) {
                true => anyhow!(
                    "this server does not offer its jobs to others: that needs Gitea 1.25 or later"
                ),
                false => error,
            }
        })?;
        let page = format!("/actions/runs/{run}");
        let found = found["workflow_runs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|run| ends(run, &page))
            .and_then(|run| run["id"].as_u64())
            .ok_or_else(|| anyhow!("Gitea has no run of that check on this commit"))?;
        let run = format!("{runs}/{found}");
        let path = format!("{run}/jobs");
        let page = format!("{page}/jobs/{job}");
        let mut job = None;
        for number in 1..=MAX_PAGES {
            let number = number.to_string();
            let query = [("limit", "50"), ("page", number.as_str())];
            let mut jobs = self.get(host, &path, &query).await?;
            let Some(jobs) = jobs["jobs"].as_array_mut().filter(|jobs| !jobs.is_empty()) else {
                break;
            };
            job = jobs
                .iter_mut()
                .find(|job| ends(job, &page))
                .map(Value::take);
            if job.is_some() {
                break;
            }
        }
        let job = job.ok_or_else(|| anyhow!("Gitea has no job of that check on this commit"))?;
        if job["head_sha"].as_str() != Some(commit) || job["conclusion"] == "success" {
            bail!("that check's job is not a failed one of this commit");
        }
        Ok((run, job))
    }

    async fn unschedule(&self, pr: &PrRef) -> Result<()> {
        let path = pull(pr, "/merge");
        self.send(&pr.repo.host, Method::DELETE, &path, &[], None)
            .await?;
        Ok(())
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
        let node = self.settled(pr).await?;
        let mut details = pull_request(&pr.repo, &node);
        details.body = Some(text(&node, "body"));
        if says(&node) {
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

    async fn merge_options(&self, pr: &PrRef) -> Result<Option<MergeOptions>> {
        let host = &pr.repo.host;
        let repo = project(&pr.repo);
        let (node, project) = tokio::join!(self.settled(pr), self.get(host, &repo, &[]));
        let (node, project) = (node?, project?);
        let target = node["base"]["ref"].as_str().unwrap_or_default();
        let head = node["head"]["sha"].as_str().unwrap_or_default();
        // A branch's name keeps its slashes in this path.
        let branch: Vec<String> = target.split('/').map(encode).collect();
        let branch = format!("{repo}/branches/{}", branch.join("/"));
        let open = node["state"] == "open";
        let draft = node["draft"] == true;
        let needs = format!("{repo}/issues/{}/dependencies", pr.number);
        let (branch, statuses, reviews, needs, scheduled) = tokio::join!(
            self.get(host, &branch, &[]),
            self.statuses(&pr.repo, head),
            self.reviews(pr),
            self.get(host, &needs, &[]),
            async {
                match open {
                    true => self.scheduled(pr).await,
                    false => None,
                }
            }
        );
        let statuses = statuses?;
        let mut options = merge_options(
            &project,
            &node,
            &branch?,
            &statuses.0,
            &reviews?.0,
            scheduled,
        )
        .ok_or_else(|| anyhow!("Gitea did not say how it can be merged"))?;
        if statuses.1 && options.state == MergeState::Ready {
            // Not all of them were seen.
            options.state = MergeState::Checks;
        }
        // Not shown where the repository has none.
        let needs = needs.unwrap_or_default();
        let mut needs = needs.as_array().into_iter().flatten();
        if needs.any(|issue| issue["state"] == "open")
            && matches!(
                options.state,
                MergeState::Ready | MergeState::Checks | MergeState::Blocked
            )
        {
            options.state = MergeState::Blocked;
            options.can_schedule = false;
            options.schedule_problem =
                Some("It depends on an issue or pull request that is still open.".into());
        }
        if draft && open && undrafted(&options.id).is_some() {
            options.can_mark_ready = project["permissions"]["push"] == true
                || self.get(host, "/user", &[]).await.is_ok_and(|me| {
                    me["login"].is_string() && me["login"] == node["user"]["login"]
                });
        }
        Ok(Some(options))
    }

    async fn merge(
        &self,
        pr: &PrRef,
        _options: &MergeOptions,
        order: &MergeOrder<'_>,
    ) -> Result<()> {
        let body = json!({
            "Do": match order.method {
                MergeMethod::Merge => "merge",
                MergeMethod::Squash => "squash",
                MergeMethod::Rebase => "rebase",
            },
            // Refused when a push came first.
            "head_commit_id": order.commit,
            // An administrator's way past the branch's rules.
            "force_merge": false,
            "merge_when_checks_succeed": order.later,
        });
        self.post(pr, &format!("/pulls/{}/merge", pr.number), body)
            .await?;
        if !order.later {
            return Ok(());
        }
        // Left to it, Gitea does not look at the commit. One pushed just
        // before is not what the user agreed to.
        let node = self.node(pr).await.map_err(|error| {
            http::doubtful(format!("the commit it was left with is unknown: {error}"))
        })?;
        let head = node["head"]["sha"].as_str().unwrap_or_default();
        if node["merged"] != true && !head.eq_ignore_ascii_case(order.commit) {
            self.unschedule(pr).await.map_err(|error| {
                http::doubtful(format!(
                    "it was pushed to meanwhile, and not taken back: {error}"
                ))
            })?;
            bail!("it was pushed to meanwhile");
        }
        Ok(())
    }

    async fn cancel_merge(&self, pr: &PrRef, _options: &MergeOptions) -> Result<()> {
        self.unschedule(pr).await
    }

    async fn mark_ready(&self, pr: &PrRef, options: &MergeOptions) -> Result<()> {
        // A draft is one by its title; the API has no other way to end it.
        let Some(title) = undrafted(&options.id) else {
            bail!("its title does not say how it is a draft: change it on Gitea");
        };
        let node = self
            .send(
                &pr.repo.host,
                Method::PATCH,
                &pull(pr, ""),
                &[],
                Some(json!({"title": title})),
            )
            .await?;
        if node["draft"] != false {
            return Err(http::unanswered("Gitea did not confirm the change"));
        }
        Ok(())
    }

    async fn check_log(&self, pr: &PrRef, id: &str, commit: &str, keep: usize) -> Result<Log> {
        let (_, job) = self.failed_job(pr, id, commit).await?;
        let number = job["id"].as_u64().unwrap_or_default();
        let host = &pr.repo.host;
        let base = self.base.clone().unwrap_or_else(|| servers::base(host));
        let url = format!(
            "{base}/api/v1{}/actions/jobs/{number}/logs",
            project(&pr.repo)
        );
        let request = || self.client.get(&url);
        let tail = http::tail(&self.credentials, Kind::Gitea, host, request, keep).await?;
        let mut steps = job["steps"].as_array().into_iter().flatten();
        let step = steps.find(|step| step["conclusion"] == "failure");
        // Times have the server's zone here.
        let ended = step
            .and_then(|step| step["completed_at"].as_str())
            .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
            .map(|time| time.to_utc().to_rfc3339());
        Ok(Log {
            tail,
            step: step.and_then(|step| Some(step["name"].as_str()?.to_owned())),
            ended,
        })
    }

    async fn rerun_check(&self, pr: &PrRef, id: &str, commit: &str) -> Result<()> {
        let (run, job) = self.failed_job(pr, id, commit).await?;
        let number = job["id"].as_u64().unwrap_or_default();
        let path = format!("{run}/jobs/{number}/rerun");
        self.send(&pr.repo.host, Method::POST, &path, &[], None)
            .await
            .map_err(|error| match missing(&error) {
                true => anyhow!("this server cannot run a check again for others: that needs Gitea 1.26 or later"),
                false => error,
            })?;
        Ok(())
    }
}

/// Whether what it says of merging means anything (see `settled`).
fn says(node: &Value) -> bool {
    node["state"] == "open" && node["draft"] != true
}

fn missing(error: &anyhow::Error) -> bool {
    error.to_string().contains("returned 404")
}

/// Whether the page of `node` is the one at `path` of the repository.
fn ends(node: &Value, path: &str) -> bool {
    let url = node["html_url"].as_str().unwrap_or_default();
    url.trim_end_matches('/').ends_with(path)
}

/// `<run>-<job>` of the page of a job of Gitea's own Actions.
fn job(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("/actions/runs/")?;
    let (run, job) = rest.trim_end_matches('/').split_once("/jobs/")?;
    let number = |text: &str| {
        !text.is_empty() && text.len() < 20 && text.bytes().all(|b| b.is_ascii_digit())
    };
    (number(run) && number(job)).then(|| format!("{run}-{job}"))
}

/// A title without the start that makes it a draft; None when it has none of
/// those Gitea knows unless its administrator chose others.
fn undrafted(title: &str) -> Option<&str> {
    let without = |title: &str| {
        ["WIP:", "[WIP]"].iter().find_map(|mark| {
            let start = title.get(..mark.len())?;
            start.eq_ignore_ascii_case(mark).then_some(mark.len())
        })
    };
    let mut rest = title;
    while let Some(mark) = without(rest) {
        rest = rest[mark..].trim_start();
    }
    (rest != title && !rest.is_empty()).then_some(rest)
}

/// Whether a required check's name (which may be a pattern) is `name`.
fn covers(pattern: &str, name: &str) -> bool {
    let pattern = regex::escape(pattern)
        .replace(r"\*", ".*")
        .replace(r"\?", ".");
    regex::Regex::new(&format!("^(?s:{pattern})$")).is_ok_and(|pattern| pattern.is_match(name))
}

/// What can be done with the pull request `node` into `branch`. Its rules
/// are Gitea's to hold to, and it does so unless told to force: this is what
/// can be seen of them without being an administrator.
fn merge_options(
    project: &Value,
    node: &Value,
    branch: &Value,
    statuses: &[Value],
    reviews: &[Value],
    scheduled: Option<Scheduled>,
) -> Option<MergeOptions> {
    let checks: Vec<(String, Outcome)> = statuses
        .iter()
        .map(|status| {
            let (check, outcome) = check(status);
            (check.name, outcome)
        })
        .collect();
    let passed = |outcome: &Outcome| matches!(outcome, Outcome::Passed);
    let required = || {
        let named = branch["status_check_contexts"].as_array();
        named.into_iter().flatten().filter_map(Value::as_str)
    };
    let all_pass = checks.iter().all(|(_, outcome)| passed(outcome));
    let required_pass = if branch["enable_status_check"] != true {
        true
    } else if required().next().is_none() {
        // Then it wants whatever there is, and something.
        all_pass && !checks.is_empty()
    } else {
        required().all(|pattern| {
            let mut of = checks.iter().filter(|(name, _)| covers(pattern, name));
            of.clone().next().is_some() && of.all(|(_, outcome)| passed(outcome))
        })
    };
    let approvals = reviews
        .iter()
        .filter(|r| r["state"] == "APPROVED" && r["official"] == true && r["dismissed"] != true)
        .count() as u64;
    let wanted = branch["required_approvals"].as_u64().unwrap_or_default();
    let merged = node["merged"] == true;
    let state = if merged || node["state"] != "open" {
        MergeState::Ended
    } else if node["draft"] == true {
        MergeState::Draft
    } else if node["mergeable"] == false {
        MergeState::Conflicts
    } else if !required_pass || approvals < wanted {
        MergeState::Blocked
    } else if !all_pass {
        MergeState::Checks
    } else {
        MergeState::Ready
    };
    let may_merge = project["archived"] != true
        && branch["user_can_merge"]
            .as_bool()
            .unwrap_or(project["permissions"]["push"] == true);
    let usual = match project["default_merge_style"].as_str() {
        Some("squash") => MergeMethod::Squash,
        Some("rebase") => MergeMethod::Rebase,
        _ => MergeMethod::Merge,
    };
    let mut methods: Vec<MergeMethod> = [
        ("allow_merge_commits", MergeMethod::Merge),
        ("allow_squash_merge", MergeMethod::Squash),
        ("allow_rebase", MergeMethod::Rebase),
    ]
    .into_iter()
    .filter(|(allowed, _)| may_merge && project[*allowed] == true)
    .map(|(_, method)| method)
    .collect();
    methods.sort_by_key(|method| *method != usual);
    let can_schedule = !methods.is_empty() && scheduled.is_none() && state == MergeState::Blocked;
    let schedule_problem = (state == MergeState::Checks && !methods.is_empty())
        .then_some("Gitea only waits for checks the branch requires, and none of these are.");
    Some(MergeOptions {
        id: node["title"].as_str()?.to_owned(),
        head: node["head"]["sha"].as_str()?.to_owned(),
        target: node["base"]["ref"].as_str()?.to_owned(),
        state,
        merged,
        methods,
        can_schedule,
        schedule_problem: schedule_problem.map(str::to_owned),
        scheduled,
        push_cancels: false,
        queue: false,
        can_mark_ready: false,
    })
}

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
        merged_at: node["merged_at"].as_str().map(str::to_owned),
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
        id: node["target_url"].as_str().and_then(job),
        // Each step of a run posts a status of its own.
        run: node["id"].as_u64().map(|id| id.to_string()),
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
