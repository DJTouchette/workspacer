//! GitLab (gitlab.com or the user's own server) through its REST API (v4).
//! What GitLab calls a merge request is a pull request here.
//!
//! Everything said on one is a *discussion*; notes GitLab writes itself
//! (pushes, assignments) are left out. CI is the statuses on the head commit,
//! which hold both pipeline jobs and what other services post. Reviews are
//! each reviewer's current state, without a text of their own.
//!
//! GitLab runs lines such as `/merge` in any text it is sent, so all text
//! goes through [`servers::plain`].
use super::{
    GitProvider, Head, HeadRef, Listed, MergeOrder, NewPullRequest, NewReview, PrQuery,
    ReviewTarget, ReviewVerdict, Sent,
    check_log::Log,
    credentials::Credentials,
    http,
    model::{
        Check, Checks, Comment, Decision, MergeMethod, MergeOptions, MergeState, Mergeable,
        Outcome, PullRequest, Reading, Review, Scheduled, State, Thread, Threads, Verdict, decide,
    },
    remote::{Kind, PrRef, Repo, encode},
};
use crate::services::workspace::servers::{self, plain};
use anyhow::{Result, anyhow, bail};
use futures_util::{StreamExt, stream};
use reqwest::Method;
use serde_json::{Value, json};
use std::sync::Arc;

const PAGE: usize = 100;
/// Pages of one list read.
const MAX_PAGES: usize = 20;
/// Inbox rows whose CI and review state are read; the rest show none.
const INBOX_DETAILS: usize = 40;

pub(crate) struct Gitlab {
    client: reqwest::Client,
    credentials: Arc<Credentials>,
    /// Tests point every host at a local server.
    base: Option<String>,
}

impl Gitlab {
    pub(crate) fn new(credentials: Arc<Credentials>, base: Option<String>) -> Self {
        Self {
            client: http::client(),
            credentials,
            base,
        }
    }

    pub(super) async fn send(
        &self,
        host: &str,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> Result<Value> {
        let base = self.base.clone().unwrap_or_else(|| servers::base(host));
        let url = format!("{base}/api/v4{path}");
        http::json(&self.credentials, Kind::Gitlab, host, || {
            let request = self.client.request(method.clone(), &url).query(query);
            match &body {
                Some(body) => request.json(body),
                None => request,
            }
        })
        .await
    }

    pub(super) async fn get(
        &self,
        host: &str,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Value> {
        self.send(host, Method::GET, path, query, None).await
    }

    /// A list, page by page, and whether there was more than is read here.
    pub(super) async fn list(
        &self,
        host: &str,
        path: &str,
        query: &[(&str, &str)],
        pages: usize,
    ) -> Result<(Vec<Value>, bool)> {
        let mut rows = Vec::new();
        let size = PAGE.to_string();
        for page in 1..=pages {
            let page = page.to_string();
            let mut query = query.to_vec();
            query.extend([("per_page", size.as_str()), ("page", page.as_str())]);
            let Value::Array(found) = self.get(host, path, &query).await? else {
                bail!("GitLab did not return a list");
            };
            let last = found.len() < PAGE;
            rows.extend(found);
            if last {
                return Ok((rows, false));
            }
        }
        Ok((rows, true))
    }

    pub(super) async fn node(&self, pr: &PrRef) -> Result<Value> {
        self.get(&pr.repo.host, &merge_request(pr, ""), &[]).await
    }

    async fn checks(&self, repo: &Repo, commit: &str) -> Option<Checks> {
        let path = format!(
            "{}/repository/commits/{}/statuses",
            project(repo),
            encode(commit)
        );
        let (statuses, more) = self.list(&repo.host, &path, &[], 3).await.ok()?;
        let checks = statuses.iter().map(check);
        Some(Checks::new(commit.to_owned(), checks, more))
    }

    /// Each reviewer's state, and whether the project still wants approvals.
    async fn reviews(&self, pr: &PrRef) -> Option<(Vec<Review>, bool)> {
        let (approvals, reviewers) = (
            merge_request(pr, "/approvals"),
            merge_request(pr, "/reviewers"),
        );
        let (approvals, reviewers) = tokio::join!(
            self.get(&pr.repo.host, &approvals, &[]),
            self.get(&pr.repo.host, &reviewers, &[]),
        );
        let (approvals, reviewers) = (approvals.ok(), reviewers.ok());
        if approvals.is_none() && reviewers.is_none() {
            return None;
        }
        let wanted = approvals
            .as_ref()
            .and_then(|a| a["approvals_left"].as_u64())
            .is_some_and(|left| left > 0);
        Some((reviews(approvals.as_ref(), reviewers.as_ref()), wanted))
    }

    /// The job `id`, when it is a failed one of `commit`: the statuses of a
    /// commit also hold what other services posted, with ids of their own.
    async fn failed_job(&self, pr: &PrRef, id: &str, commit: &str) -> Result<String> {
        let path = format!("{}/jobs/{}", project(&pr.repo), encode(id));
        let job = self.get(&pr.repo.host, &path, &[]).await;
        let job = job.map_err(|error| match error.to_string().contains("returned 404") {
            true => anyhow!("GitLab has no job for that check: another service reported it"),
            false => error,
        })?;
        if job["commit"]["id"].as_str() != Some(commit) || job["status"] != "failed" {
            bail!("that check's job is not a failed one of this commit");
        }
        Ok(path)
    }

    async fn note(&self, pr: &PrRef, body: &str) -> Result<Value> {
        self.send(
            &pr.repo.host,
            Method::POST,
            &merge_request(pr, "/notes"),
            &[],
            Some(json!({"body": body})),
        )
        .await
    }

    async fn me(&self, host: &str) -> Result<String> {
        self.get(host, "/user", &[]).await?["username"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("GitLab did not say who is signed in"))
    }

    /// `reviewer`'s state on `pr`: `unreviewed`, `requested_changes`, ….
    async fn state_of(&self, pr: &PrRef, reviewer: &str) -> Result<Option<String>> {
        let path = merge_request(pr, "/reviewers");
        let list = self.get(&pr.repo.host, &path, &[]).await?;
        Ok(list
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["user"]["username"].as_str() == Some(reviewer))
            .and_then(|r| r["state"].as_str())
            .map(str::to_owned))
    }

    /// Open merge requests of `repos` the user is part of as `query` says.
    async fn open(
        &self,
        repos: &[Repo],
        query: &[(&str, &str)],
    ) -> Result<(Vec<(Repo, Value)>, bool)> {
        let mut query = query.to_vec();
        query.extend([("state", "opened"), ("order_by", "updated_at")]);
        let (nodes, more) = self
            .list(&repos[0].host, "/merge_requests", &query, 1)
            .await?;
        let nodes = nodes.into_iter().filter_map(|node| {
            let full = node["references"]["full"].as_str()?;
            let (path, _) = full.rsplit_once('!')?;
            let repo = repos
                .iter()
                .find(|repo| repo.display().eq_ignore_ascii_case(path))?;
            Some((repo.clone(), node))
        });
        Ok((nodes.collect(), more))
    }
}

/// `/projects/<path>`: GitLab takes a project's whole path as one segment.
fn project(repo: &Repo) -> String {
    format!("/projects/{}", encode(&repo.display()))
}

pub(super) fn merge_request(pr: &PrRef, rest: &str) -> String {
    format!("{}/merge_requests/{}{rest}", project(&pr.repo), pr.number)
}

impl GitProvider for Gitlab {
    async fn pull_request(&self, pr: &PrRef) -> Result<PullRequest> {
        let node = self.node(pr).await?;
        let mut details = pull_request(&pr.repo, &node);
        details.body = Some(text(&node, "description"));
        details.mergeable = mergeable(&node);
        let commit = details.head_commit.clone().unwrap_or_default();
        let (checks, reviews) = tokio::join!(self.checks(&pr.repo, &commit), self.reviews(pr));
        details.checks = checks;
        if let Some((reviews, wanted)) = reviews {
            details.review_decision =
                decide(&reviews).filter(|d| !(wanted && *d == Decision::Approved));
            if wanted && details.review_decision.is_none() {
                details.review_decision = Some(Decision::ReviewRequired);
            }
            details.reviews = Some(reviews);
        }
        Ok(details)
    }

    async fn read(&self, pr: &PrRef) -> Result<Reading> {
        let (details, threads) = tokio::join!(self.pull_request(pr), self.threads(pr));
        Ok(Reading {
            details: details.ok(),
            threads: threads?,
        })
    }

    async fn for_branch(&self, repo: &Repo, branch: &str) -> Result<Option<PullRequest>> {
        let path = format!("{}/merge_requests", project(repo));
        let found = self
            .get(
                &repo.host,
                &path,
                &[("source_branch", branch), ("state", "opened")],
            )
            .await?;
        // A fork's branch of the same name is not this repository's.
        Ok(found
            .as_array()
            .into_iter()
            .flatten()
            .find(|node| node["source_project_id"] == node["target_project_id"])
            .map(|node| pull_request(repo, node)))
    }

    async fn threads(&self, pr: &PrRef) -> Result<Threads> {
        let (discussions, truncated) = self
            .list(
                &pr.repo.host,
                &merge_request(pr, "/discussions"),
                &[],
                MAX_PAGES,
            )
            .await?;
        let page = pr.url();
        Ok(Threads {
            threads: discussions
                .iter()
                .filter_map(|node| thread(node, &page))
                .collect(),
            truncated,
        })
    }

    async fn reply(&self, pr: &PrRef, thread: &str, body: &str) -> Result<Comment> {
        discussion(thread)?;
        let note = self
            .send(
                &pr.repo.host,
                Method::POST,
                &merge_request(pr, &format!("/discussions/{thread}/notes")),
                &[],
                Some(json!({"body": plain(body)})),
            )
            .await?;
        Ok(comment(&note, &pr.url()))
    }

    async fn search(&self, repo: &Repo, query: &PrQuery, limit: usize) -> Result<Vec<PullRequest>> {
        let path = format!("{}/merge_requests", project(repo));
        let mut params = vec![
            ("state", "all"),
            ("order_by", "updated_at"),
            ("per_page", "100"),
        ];
        if matches!(query, PrQuery::Newest) {
            params[0].1 = "opened";
            params[1].1 = "created_at";
        }
        if let PrQuery::Text(words) = query {
            params.extend([("search", words.as_str()), ("in", "title")]);
        }
        let list = self.get(&repo.host, &path, &params);
        let exact = async {
            match query {
                PrQuery::Number(number) => self
                    .get(&repo.host, &format!("{path}/{number}"), &[])
                    .await
                    .ok(),
                _ => None,
            }
        };
        let (list, exact) = tokio::join!(list, exact);
        let mut found: Vec<PullRequest> = Vec::new();
        let list = list?;
        for node in exact.iter().chain(list.as_array().into_iter().flatten()) {
            let pr = pull_request(repo, node);
            if query.matches(&pr) && !found.iter().any(|known| known.number == pr.number) {
                found.push(pr);
            }
        }
        found.truncate(limit);
        Ok(found)
    }

    async fn comment(&self, pr: &PrRef, body: &str) -> Result<(String, Comment)> {
        // As a discussion, which others can answer and resolve.
        let node = self
            .send(
                &pr.repo.host,
                Method::POST,
                &merge_request(pr, "/discussions"),
                &[],
                Some(json!({"body": plain(body)})),
            )
            .await?;
        let comment = comment(&node["notes"][0], &pr.url());
        Ok((text(&node, "id"), comment))
    }

    async fn set_resolved(&self, pr: &PrRef, thread: &str, resolved: bool) -> Result<()> {
        discussion(thread)?;
        self.send(
            &pr.repo.host,
            Method::PUT,
            &merge_request(pr, &format!("/discussions/{thread}")),
            &[],
            Some(json!({"resolved": resolved})),
        )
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
        let node = self
            .send(
                &repo.host,
                Method::POST,
                &format!("{}/merge_requests", project(repo)),
                &[],
                Some(json!({
                    "source_branch": request.head,
                    "target_branch": request.base,
                    "title": if request.draft {
                        format!("Draft: {}", request.title)
                    } else {
                        request.title.to_owned()
                    },
                    "description": plain(request.body),
                })),
            )
            .await?;
        if !node["iid"].is_u64() {
            bail!("GitLab did not return the new merge request");
        }
        Ok(pull_request(repo, &node))
    }

    async fn inbox(&self, repos: &[Repo]) -> Result<Listed> {
        let me = self.me(&repos[0].host).await?;
        let reviewer = [("scope", "all"), ("reviewer_username", me.as_str())];
        let (asked, mine) = tokio::try_join!(
            self.open(repos, &reviewer),
            self.open(repos, &[("scope", "created_by_me")]),
        )?;
        let row = |(index, (repo, node)): (usize, (Repo, Value)), review: bool| {
            let me = &me;
            async move {
                let mut row = pull_request(&repo, &node);
                if index >= INBOX_DETAILS {
                    return Some(row);
                }
                let pr = PrRef {
                    number: row.number,
                    repo,
                };
                // Being a reviewer outlasts the review.
                if review
                    && let Ok(Some(state)) = self.state_of(&pr, me).await
                    && !matches!(state.as_str(), "unreviewed" | "review_started")
                {
                    return None;
                }
                if let Some(commit) = row.head_commit.clone() {
                    row.checks = self.checks(&pr.repo, &commit).await;
                }
                Some(row)
            }
        };
        let truncated = asked.1 || mine.1;
        let asked: Vec<_> = asked
            .0
            .into_iter()
            .enumerate()
            .map(|r| row(r, true))
            .collect();
        let mine: Vec<_> = mine
            .0
            .into_iter()
            .enumerate()
            .map(|r| row(r, false))
            .collect();
        let (review, mine): (Vec<_>, Vec<_>) = tokio::join!(
            stream::iter(asked).buffered(4).collect(),
            stream::iter(mine).buffered(4).collect(),
        );
        Ok(Listed {
            review: review.into_iter().flatten().collect(),
            mine: mine.into_iter().flatten().collect(),
            truncated,
            problem: None,
        })
    }

    async fn head(&self, pr: &PrRef) -> Result<Head> {
        Ok(Head {
            details: self.pull_request(pr).await?,
            // GitLab keeps every head there, a fork's included.
            from: HeadRef::Pull,
        })
    }

    async fn review_target(&self, pr: &PrRef) -> Result<ReviewTarget> {
        let (node, me) = tokio::try_join!(self.node(pr), self.me(&pr.repo.host))?;
        match node["sha"].as_str() {
            Some(head) => Ok(ReviewTarget {
                id: me,
                head: head.to_owned(),
            }),
            None => bail!("GitLab did not say which commit is at its head"),
        }
    }

    async fn submit_review(
        &self,
        pr: &PrRef,
        target: &ReviewTarget,
        review: &NewReview<'_>,
    ) -> Result<Sent> {
        let body = plain(review.body);
        match review.verdict {
            ReviewVerdict::Comment => {
                self.note(pr, &body).await?;
                Ok(Sent::Whole)
            }
            // The one command sent on purpose: the text and the verdict in a
            // single request.
            ReviewVerdict::RequestChanges => {
                let body = format!("{body}\n\n/submit_review requested_changes");
                self.note(pr, &body).await?;
                match self.state_of(pr, &target.id).await {
                    Ok(Some(state)) if state == "requested_changes" => Ok(Sent::Whole),
                    Ok(_) => Ok(Sent::CommentOnly(
                        "GitLab posted the text but did not record that you request changes".into(),
                    )),
                    Err(error) => Ok(Sent::CommentOnly(format!(
                        "GitLab posted the text, but not whether it took the request for changes: {error}"
                    ))),
                }
            }
            ReviewVerdict::Approve => {
                if !body.is_empty() {
                    self.note(pr, &body).await?;
                }
                // With the commit, GitLab refuses it when a push came first.
                let approved = self
                    .send(
                        &pr.repo.host,
                        Method::POST,
                        &merge_request(pr, "/approve"),
                        &[],
                        Some(json!({"sha": target.head})),
                    )
                    .await;
                match approved {
                    Ok(_) => Ok(Sent::Whole),
                    Err(error) if body.is_empty() => Err(error),
                    Err(error) => Ok(Sent::CommentOnly(error.to_string())),
                }
            }
        }
    }

    async fn merge_options(&self, pr: &PrRef) -> Result<Option<MergeOptions>> {
        let host = &pr.repo.host;
        let path = project(&pr.repo);
        let (node, project) = tokio::join!(self.node(pr), self.get(host, &path, &[]));
        let (node, project) = (node?, project?);
        let mut options = merge_options(&project, &node)
            .ok_or_else(|| anyhow!("GitLab did not say how it can be merged"))?;
        if options.state == MergeState::Draft {
            let level = |of: &str| project["permissions"][of]["access_level"].as_u64();
            let developer = level("project_access").max(level("group_access")) >= Some(30);
            options.can_mark_ready = developer
                || !options.methods.is_empty()
                || self
                    .me(host)
                    .await
                    .is_ok_and(|me| me == user(&node["author"]));
        }
        Ok(Some(options))
    }

    async fn merge(
        &self,
        pr: &PrRef,
        _options: &MergeOptions,
        order: &MergeOrder<'_>,
    ) -> Result<()> {
        // With `sha`, GitLab refuses it when a push came first. It also drops
        // a merge it was left with when somebody pushes.
        let mut body = json!({
            "sha": order.commit,
            "squash": order.method == MergeMethod::Squash,
        });
        if order.later {
            body["auto_merge"] = json!(true);
            // Its name before 17.11.
            body["merge_when_pipeline_succeeds"] = json!(true);
        }
        let path = merge_request(pr, "/merge");
        let node = self
            .send(&pr.repo.host, Method::PUT, &path, &[], Some(body))
            .await?;
        let merged = node["state"] == "merged";
        if !merged && !(order.later && node["merge_when_pipeline_succeeds"] == true) {
            return Err(http::unanswered("GitLab did not confirm the merge"));
        }
        Ok(())
    }

    async fn cancel_merge(&self, pr: &PrRef, _options: &MergeOptions) -> Result<()> {
        let path = merge_request(pr, "/cancel_merge_when_pipeline_succeeds");
        let reply = self
            .send(&pr.repo.host, Method::POST, &path, &[], None)
            .await?;
        if reply["status"] == "error" {
            bail!("GitLab did not take it back: {}", text(&reply, "message"));
        }
        Ok(())
    }

    async fn mark_ready(&self, pr: &PrRef, options: &MergeOptions) -> Result<()> {
        // A draft is one by its title; the API has no other way to end it.
        let title = undrafted(&options.id);
        if title.is_empty() || title == options.id {
            bail!("its title does not say how it is a draft: change it on GitLab");
        }
        let path = merge_request(pr, "");
        let node = self
            .send(
                &pr.repo.host,
                Method::PUT,
                &path,
                &[],
                Some(json!({"title": title})),
            )
            .await?;
        if node["draft"] != false {
            return Err(http::unanswered("GitLab did not confirm the change"));
        }
        Ok(())
    }

    async fn check_log(&self, pr: &PrRef, id: &str, commit: &str, keep: usize) -> Result<Log> {
        let path = self.failed_job(pr, id, commit).await?;
        let base = self
            .base
            .clone()
            .unwrap_or_else(|| servers::base(&pr.repo.host));
        let url = format!("{base}/api/v4{path}/trace");
        let request = || self.client.get(&url);
        let tail = http::tail(
            &self.credentials,
            Kind::Gitlab,
            &pr.repo.host,
            request,
            keep,
        )
        .await?;
        Ok(Log {
            tail,
            step: None,
            ended: None,
        })
    }

    async fn rerun_check(&self, pr: &PrRef, id: &str, commit: &str) -> Result<()> {
        let path = format!("{}/retry", self.failed_job(pr, id, commit).await?);
        self.send(&pr.repo.host, Method::POST, &path, &[], None)
            .await?;
        Ok(())
    }
}

/// A title without what makes it a draft.
fn undrafted(title: &str) -> &str {
    let mut rest = title.trim_start();
    'marks: loop {
        for mark in ["[draft]", "(draft)", "draft:"] {
            if let Some(start) = rest.get(..mark.len())
                && start.eq_ignore_ascii_case(mark)
            {
                rest = rest[mark.len()..].trim_start();
                continue 'marks;
            }
        }
        return rest;
    }
}

/// What can be done with the merge request `node` of `project`.
fn merge_options(project: &Value, node: &Value) -> Option<MergeOptions> {
    let pipeline = node["head_pipeline"]["status"].as_str();
    let running = matches!(
        pipeline,
        Some(
            "created" | "waiting_for_resource" | "preparing" | "pending" | "running" | "scheduled"
        )
    );
    let passed = matches!(pipeline, None | Some("success" | "skipped"));
    // `merge_status` is all that servers from before 15.6 say.
    let status = node["detailed_merge_status"]
        .as_str()
        .or(node["merge_status"].as_str());
    let state = match (node["state"].as_str()?, status) {
        ("merged" | "closed", _) => MergeState::Ended,
        _ if node["draft"] == true || node["work_in_progress"] == true => MergeState::Draft,
        _ if node["has_conflicts"] == true => MergeState::Conflicts,
        // "locked": it is being merged right now.
        ("opened", Some("mergeable" | "can_be_merged")) if passed => MergeState::Ready,
        ("opened", Some("mergeable" | "can_be_merged")) => MergeState::Checks,
        ("opened", Some("conflict")) => MergeState::Conflicts,
        ("opened", Some("need_rebase")) => MergeState::Behind,
        ("opened", Some("draft_status")) => MergeState::Draft,
        (
            "opened",
            Some("checking" | "unchecked" | "preparing" | "approvals_syncing")
            | Some("cannot_be_merged_recheck" | "cannot_be_merged_rechecking")
            | None,
        ) => MergeState::Unknown,
        ("opened", Some(_)) => MergeState::Blocked,
        _ => MergeState::Unknown,
    };
    // How commits land is one setting of the project; only squashing can be
    // the user's choice.
    let plain = match project["merge_method"].as_str() {
        Some("ff") => MergeMethod::Rebase,
        _ => MergeMethod::Merge,
    };
    let methods = if node["user"]["can_merge"] != true {
        Vec::new()
    } else {
        match project["squash_option"].as_str() {
            Some("never") => vec![plain],
            Some("always") => vec![MergeMethod::Squash],
            // Merged with `squash: false`, it is squashed all the same.
            _ if node["squash"] == true => vec![MergeMethod::Squash],
            _ => vec![plain, MergeMethod::Squash],
        }
    };
    let scheduled = (state != MergeState::Ended && node["merge_when_pipeline_succeeds"] == true)
        .then(|| Scheduled {
            method: Some(match node["squash"] == true {
                true => MergeMethod::Squash,
                false => plain,
            }),
            by: user(&node["merge_user"]),
        });
    let queue = project["merge_trains_enabled"] == true;
    // With nothing left to wait for, GitLab would merge it at once, and past
    // the train at that.
    let waits = match state {
        MergeState::Blocked => running || !queue,
        MergeState::Ready | MergeState::Checks => running,
        _ => false,
    };
    let can_schedule = !methods.is_empty() && scheduled.is_none() && waits;
    let schedule_problem = if can_schedule || methods.is_empty() || scheduled.is_some() {
        None
    } else if queue && !matches!(state, MergeState::Ended | MergeState::Draft) {
        Some("Its pipeline does not run right now: add it to the merge train on GitLab.")
    } else if state == MergeState::Checks {
        Some("GitLab only waits for a pipeline that still runs.")
    } else {
        None
    };
    Some(MergeOptions {
        id: node["title"].as_str()?.to_owned(),
        head: node["sha"].as_str()?.to_owned(),
        target: node["target_branch"].as_str()?.to_owned(),
        state,
        merged: node["state"] == "merged",
        methods,
        can_schedule,
        schedule_problem: schedule_problem.map(str::to_owned),
        scheduled,
        push_cancels: true,
        queue,
        can_mark_ready: false,
    })
}

/// A CI job's id. Jobs and the statuses other services report are numbered
/// together, and GitLab leaves out the page of a job of its own. A status
/// from outside may have none either: there is no job of its number then.
fn job(node: &Value) -> Option<String> {
    let id = node["id"].as_u64()?;
    node["target_url"]
        .as_str()
        .unwrap_or_default()
        .is_empty()
        .then(|| id.to_string())
}

/// A discussion's id goes into a path: only what GitLab hands out.
fn discussion(id: &str) -> Result<()> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        bail!("invalid GitLab thread id");
    }
    Ok(())
}

fn text(node: &Value, key: &str) -> String {
    node[key].as_str().unwrap_or_default().to_owned()
}

fn user(node: &Value) -> String {
    node["username"].as_str().unwrap_or("ghost").to_owned()
}

fn pull_request(repo: &Repo, node: &Value) -> PullRequest {
    let number = node["iid"].as_u64().unwrap_or_default();
    PullRequest {
        provider: Kind::Gitlab,
        url: repo.pull_request_url(number),
        repo: repo.display(),
        number,
        title: text(node, "title"),
        state: match node["state"].as_str() {
            Some("merged") => State::Merged,
            Some("closed") => State::Closed,
            _ if node["draft"] == true => State::Draft,
            _ => State::Open,
        },
        source_branch: text(node, "source_branch"),
        target_branch: text(node, "target_branch"),
        author: user(&node["author"]),
        created_at: node["created_at"].as_str().map(str::to_owned),
        merged_at: node["merged_at"].as_str().map(str::to_owned),
        head_commit: node["sha"].as_str().map(str::to_owned),
        body: None,
        review_decision: None,
        reviews: None,
        reviews_truncated: false,
        checks: None,
        mergeable: None,
    }
}

fn mergeable(node: &Value) -> Option<Mergeable> {
    if node["state"] != "opened" {
        return None;
    }
    if node["has_conflicts"] == true {
        return Some(Mergeable::Conflicts);
    }
    match node["merge_status"].as_str() {
        // Any other reason it cannot be merged is not a conflict.
        Some("can_be_merged" | "cannot_be_merged") => Some(Mergeable::Clean),
        _ => None,
    }
}

fn check(node: &Value) -> (Check, Outcome) {
    let outcome = match node["status"].as_str() {
        Some("success" | "skipped") => Outcome::Passed,
        Some("failed") if node["allow_failure"] == true => Outcome::Passed,
        Some("failed") => Outcome::Failed,
        Some("manual") if node["allow_failure"] == true => Outcome::Passed,
        Some("canceled" | "manual") => Outcome::Stopped,
        _ => Outcome::Pending,
    };
    let check = Check {
        name: text(node, "name"),
        url: node["target_url"].as_str().map(str::to_owned),
        id: job(node),
        run: None,
    };
    (check, outcome)
}

/// Reviewers' states, with approvals by people who are not reviewers. The id
/// has the state in it: another verdict is another review.
fn reviews(approvals: Option<&Value>, reviewers: Option<&Value>) -> Vec<Review> {
    let list = |value: Option<&Value>| value.and_then(Value::as_array).cloned().unwrap_or_default();
    let review = |name: String, state: &str, verdict| Review {
        id: format!("{name}:{state}"),
        author: name,
        verdict,
        body: String::new(),
        submitted_at: None,
        url: None,
    };
    let mut found: Vec<Review> = list(reviewers)
        .iter()
        .filter_map(|reviewer| {
            let state = reviewer["state"].as_str()?;
            let verdict = match state {
                "approved" => Verdict::Approved,
                "requested_changes" => Verdict::ChangesRequested,
                "reviewed" => Verdict::Commented,
                _ => return None,
            };
            Some(review(user(&reviewer["user"]), state, verdict))
        })
        .collect();
    for approval in list(approvals.map(|a| &a["approved_by"])) {
        let name = user(&approval["user"]);
        if !found.iter().any(|r| r.author == name) {
            found.push(review(name, "approved", Verdict::Approved));
        }
    }
    found
}

fn comment(node: &Value, page: &str) -> Comment {
    let id = node["id"].as_u64().map(|id| id.to_string());
    Comment {
        url: id.as_ref().map(|id| format!("{page}#note_{id}")),
        id: id.unwrap_or_default(),
        author: user(&node["author"]),
        body: text(node, "body"),
        created_at: node["created_at"].as_str().map(str::to_owned),
    }
}

/// A discussion people take part in.
fn thread(node: &Value, page: &str) -> Option<Thread> {
    let notes: Vec<&Value> = node["notes"]
        .as_array()?
        .iter()
        .filter(|note| note["system"] != true)
        .collect();
    let first = notes.first()?;
    let position = &first["position"];
    let line = |key: &str| position[key].as_u64();
    Some(Thread {
        id: text(node, "id"),
        path: position["new_path"]
            .as_str()
            .or_else(|| position["old_path"].as_str())
            .map(str::to_owned),
        line: line("new_line").or_else(|| line("old_line")),
        resolvable: first["resolvable"] == true,
        resolved: first["resolved"] == true,
        outdated: false,
        comments: notes.into_iter().map(|note| comment(note, page)).collect(),
    })
}
