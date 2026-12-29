//! Azure DevOps through its Git REST API (7.1). Pull request threads carry
//! a status: `active` and `pending` are open; `fixed`, `wontFix`, `closed`
//! and `byDesign` count as resolved. Threads made only of system comments
//! (votes, pushes, policy updates) are not discussion and are left out.
//!
//! CI is in two places: build policies on the target branch (policy
//! evaluations) and the statuses pipelines and other services post on a
//! commit. Reviews are the reviewers' current votes; they carry no text.
use super::{
    GitProvider, Head, HeadRef, Listed, MergeOrder, NewPullRequest, NewReview, PrQuery,
    ReviewTarget, ReviewVerdict, Sent,
    check_log::Log,
    credentials::Credentials,
    http,
    model::{
        Check, CheckState, Checks, Comment, Decision, MergeMethod, MergeOptions, MergeState,
        Mergeable, Outcome, PullRequest, Reading, Review, Scheduled, State, Thread, Threads,
        Verdict,
    },
    remote::{Kind, PrRef, Repo, encode},
};
use anyhow::{Result, anyhow, bail};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::sync::Arc;

const API_VERSION: &str = "7.1";
/// Azure DevOps' own limits on a new pull request's title and description.
pub(crate) const TITLE_LIMIT: usize = 400;
pub(crate) const DESCRIPTION_LIMIT: usize = 4000;
/// Inbox rows whose CI is read (two requests each); the rest show none.
const INBOX_CHECKS: usize = 40;
/// How often, and how long apart, a merge is looked at while Azure DevOps
/// still makes it.
const MERGE_LOOKS: usize = 6;
const MERGE_LOOK_AFTER: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 10 } else { 1_500 });

pub(crate) struct Azure {
    client: reqwest::Client,
    credentials: Arc<Credentials>,
    /// Tests point every organisation at a local server.
    base: Option<String>,
}

impl Azure {
    pub(crate) fn new(credentials: Arc<Credentials>, base: Option<String>) -> Self {
        Self {
            client: http::client(),
            credentials,
            base,
        }
    }

    fn project(&self, repo: &Repo) -> String {
        format!(
            "{}/{}/{}",
            self.base
                .clone()
                .unwrap_or_else(|| format!("https://{}", repo.host)),
            encode(&repo.owner),
            encode(repo.project.as_deref().unwrap_or_default()),
        )
    }

    fn repository(&self, repo: &Repo) -> String {
        format!(
            "{}/_apis/git/repositories/{}",
            self.project(repo),
            encode(&repo.name)
        )
    }

    /// The list at `path` in the project.
    async fn list(&self, repo: &Repo, path: &str, query: &[(&str, &str)]) -> Result<Vec<Value>> {
        let url = format!("{}/_apis/{path}", self.project(repo));
        let mut reply = http::json(&self.credentials, Kind::AzureDevops, &repo.host, || {
            self.client.get(&url).query(query)
        })
        .await?;
        match reply["value"].take() {
            Value::Array(list) => Ok(list),
            _ => bail!("Azure DevOps did not return a list"),
        }
    }

    /// How the target branch's policies judge the pull request.
    async fn policies(&self, pr: &PrRef, node: &Value) -> Result<Vec<Value>> {
        let project = node["repository"]["project"]["id"]
            .as_str()
            .ok_or_else(|| anyhow!("Azure DevOps did not say which project it is in"))?;
        let artifact = format!("vstfs:///CodeReview/CodeReviewId/{project}/{}", pr.number);
        let query = [
            ("api-version", "7.1-preview.1"),
            ("artifactId", artifact.as_str()),
        ];
        self.list(&pr.repo, "policy/evaluations", &query).await
    }

    /// CI on the pull request's last commit, from whichever of the two
    /// places can be read.
    async fn checks(&self, pr: &PrRef, node: &Value) -> Option<Checks> {
        let policies = self.policies(pr, node).await.ok();
        self.checks_with(pr, node, policies).await
    }

    async fn checks_with(
        &self,
        pr: &PrRef,
        node: &Value,
        policies: Option<Vec<Value>>,
    ) -> Option<Checks> {
        let commit = node["lastMergeSourceCommit"]["commitId"].as_str()?;
        let path = format!(
            "git/repositories/{}/commits/{}/statuses",
            encode(&pr.repo.name),
            encode(commit)
        );
        let statuses = self.list(
            &pr.repo,
            &path,
            &[
                ("api-version", API_VERSION),
                ("latestOnly", "true"),
                ("top", "1000"),
            ],
        );
        let statuses = statuses.await.ok();
        if policies.is_none() && statuses.is_none() {
            return None;
        }
        let builds = format!("{}/_build/results?buildId=", self.project(&pr.repo));
        let mut found: Vec<(Check, Outcome)> = policies
            .iter()
            .flatten()
            .filter_map(|policy| policy_check(policy, commit, &builds))
            .collect();
        for (check, outcome) in statuses.iter().flatten().filter_map(commit_status) {
            // A policy's build posts its status too.
            let known = check
                .url
                .as_deref()
                .and_then(build_id)
                .is_some_and(|id: String| {
                    found
                        .iter()
                        .any(|(c, _)| c.url.as_deref().and_then(build_id).as_ref() == Some(&id))
                });
            if !known {
                found.push((check, outcome));
            }
        }
        Some(Checks::new(commit.to_owned(), found, false))
    }

    async fn change(&self, pr: &PrRef, body: Value) -> Result<Value> {
        let path = format!("/pullrequests/{}", pr.number);
        self.send(&pr.repo, reqwest::Method::PATCH, &path, &[], Some(body))
            .await
    }

    /// The build `id`, when it is a failed one of `commit`, and its address.
    /// A pull request's build is of the merge it would make; the commit it
    /// was started for is told beside that.
    async fn failed_build(&self, repo: &Repo, id: &str, commit: &str) -> Result<String> {
        let url = format!("{}/_apis/build/builds/{}", self.project(repo), encode(id));
        let build = self.build(repo, &url).await?;
        // In a repository of Azure DevOps itself, only what the build was
        // started with has it, as JSON in a string.
        let started = build["parameters"].as_str().unwrap_or_default();
        let started: Value = serde_json::from_str(started).unwrap_or_default();
        let of = started["system.pullRequest.sourceCommitId"]
            .as_str()
            .or(build["triggerInfo"]["pr.sourceSha"].as_str())
            .or(build["sourceVersion"].as_str());
        if !of.is_some_and(|of| of.eq_ignore_ascii_case(commit)) || build["result"] != "failed" {
            bail!("that check's build is not a failed one of this commit");
        }
        Ok(url)
    }

    /// The commit the source branch is at. The pull request itself names the
    /// one of its last trial merge, which comes some time after a push.
    async fn tip(&self, repo: &Repo, node: &Value) -> Result<String> {
        let source = match &node["forkSource"]["repository"]["id"] {
            Value::Null => &node["repository"]["id"],
            fork => fork,
        };
        let (Some(source), Some(name)) = (source.as_str(), node["sourceRefName"].as_str()) else {
            bail!("Azure DevOps did not say which branch it comes from");
        };
        let url = format!(
            "{}/_apis/git/repositories/{}/refs",
            self.organization(repo),
            encode(source)
        );
        let filter = name.strip_prefix("refs/").unwrap_or(name);
        let refs = http::json(&self.credentials, Kind::AzureDevops, &repo.host, || {
            self.client
                .get(&url)
                .query(&[("api-version", API_VERSION), ("filter", filter)])
        })
        .await?;
        // The filter is what a name starts with.
        let mut refs = refs["value"].as_array().into_iter().flatten();
        refs.find(|found| found["name"] == name)
            .and_then(|found| found["objectId"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("Azure DevOps did not say where its branch is"))
    }

    async fn build(&self, repo: &Repo, url: &str) -> Result<Value> {
        http::json(&self.credentials, Kind::AzureDevops, &repo.host, || {
            self.client.get(url).query(&[("api-version", API_VERSION)])
        })
        .await
    }

    fn organization(&self, repo: &Repo) -> String {
        format!(
            "{}/{}",
            self.base
                .clone()
                .unwrap_or_else(|| format!("https://{}", repo.host)),
            encode(&repo.owner),
        )
    }

    /// The signed-in user's id in the organisation.
    async fn me(&self, repo: &Repo) -> Result<String> {
        let url = format!("{}/_apis/connectionData", self.organization(repo));
        let reply = http::json(&self.credentials, Kind::AzureDevops, &repo.host, || {
            self.client
                .get(&url)
                .query(&[("api-version", "7.1-preview.1")])
        })
        .await?;
        reply["authenticatedUser"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("Azure DevOps did not say who is signed in"))
    }

    /// A project's active pull requests by reviewer or creator, those of
    /// `repos` only, and whether there were more.
    async fn open(
        &self,
        repos: &[&Repo],
        by: &str,
        id: &str,
    ) -> Result<(Vec<(Repo, Value)>, bool)> {
        const TOP: usize = 100;
        let nodes = self
            .list(
                repos[0],
                "git/pullrequests",
                &[
                    ("api-version", API_VERSION),
                    ("searchCriteria.status", "active"),
                    (by, id),
                    ("$top", &TOP.to_string()),
                ],
            )
            .await?;
        let more = nodes.len() == TOP;
        let nodes = nodes.into_iter().filter_map(|node| {
            let name = node["repository"]["name"].as_str()?;
            let repo = repos.iter().find(|r| r.name.eq_ignore_ascii_case(name))?;
            Some(((*repo).clone(), node))
        });
        Ok((nodes.collect(), more))
    }

    /// `context` says where in the code it goes, if anywhere.
    pub(super) async fn thread(
        &self,
        pr: &PrRef,
        body: &str,
        status: &str,
        context: Value,
    ) -> Result<Value> {
        let mut thread = json!({
            "comments": [{"parentCommentId": 0, "content": body, "commentType": 1}],
            "status": status,
        });
        if let (Some(thread), Value::Object(context)) = (thread.as_object_mut(), context) {
            thread.extend(context);
        }
        self.send(
            &pr.repo,
            reqwest::Method::POST,
            &format!("/pullrequests/{}/threads", pr.number),
            &[],
            Some(thread),
        )
        .await
    }

    async fn node(&self, pr: &PrRef) -> Result<Value> {
        self.send(
            &pr.repo,
            reqwest::Method::GET,
            &format!("/pullrequests/{}", pr.number),
            &[],
            None,
        )
        .await
    }

    /// What is below the pull request (`/iterations`).
    pub(super) async fn below(
        &self,
        pr: &PrRef,
        rest: &str,
        query: &[(&str, &str)],
    ) -> Result<Value> {
        let path = format!("/pullrequests/{}{rest}", pr.number);
        self.send(&pr.repo, reqwest::Method::GET, &path, query, None)
            .await
    }

    /// A file's content by its object id; `None` when it is over `max` bytes.
    pub(super) async fn blob(&self, repo: &Repo, id: &str, max: usize) -> Result<Option<Vec<u8>>> {
        let url = format!("{}/blobs/{}", self.repository(repo), encode(id));
        http::bytes(
            &self.credentials,
            Kind::AzureDevops,
            &repo.host,
            max,
            || {
                self.client
                    .get(&url)
                    .query(&[("api-version", API_VERSION), ("$format", "octetstream")])
            },
        )
        .await
    }

    async fn send(
        &self,
        repo: &Repo,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> Result<Value> {
        let url = format!("{}{path}", self.repository(repo));
        http::json(&self.credentials, Kind::AzureDevops, &repo.host, || {
            let request = self
                .client
                .request(method.clone(), &url)
                .query(&[("api-version", API_VERSION)])
                .query(query);
            match &body {
                Some(body) => request.json(body),
                None => request,
            }
        })
        .await
    }
}

impl GitProvider for Azure {
    async fn pull_request(&self, pr: &PrRef) -> Result<PullRequest> {
        let node = self.node(pr).await?;
        let mut details = pull_request(&pr.repo, &node);
        details.body = Some(text(&node, "description"));
        details.checks = self.checks(pr, &node).await;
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
        let source = format!("refs/heads/{branch}");
        let value = self
            .send(
                repo,
                reqwest::Method::GET,
                "/pullrequests",
                &[
                    ("searchCriteria.sourceRefName", &source),
                    ("searchCriteria.status", "active"),
                    ("$top", "20"),
                ],
                None,
            )
            .await?;
        // A pull request from a fork's branch of the same name carries
        // `forkSource`: it is not this repository's branch.
        Ok(value["value"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|pr| pr["forkSource"].is_null())
            .map(|pr| pull_request(repo, pr)))
    }

    async fn default_branch(&self, repo: &Repo) -> Result<Option<String>> {
        let value = self.send(repo, reqwest::Method::GET, "", &[], None).await?;
        Ok(value["defaultBranch"]
            .as_str()
            .map(branch)
            .filter(|name| !name.is_empty()))
    }

    async fn create(&self, repo: &Repo, request: &NewPullRequest<'_>) -> Result<PullRequest> {
        // Azure DevOps refuses longer ones; say so before asking.
        if request.title.chars().count() > TITLE_LIMIT {
            bail!("Azure DevOps pull request titles are at most {TITLE_LIMIT} characters");
        }
        if request.body.chars().count() > DESCRIPTION_LIMIT {
            bail!(
                "Azure DevOps pull request descriptions are at most {DESCRIPTION_LIMIT} characters"
            );
        }
        let value = self
            .send(
                repo,
                reqwest::Method::POST,
                "/pullrequests",
                &[],
                Some(json!({
                    "sourceRefName": format!("refs/heads/{}", request.head),
                    "targetRefName": format!("refs/heads/{}", request.base),
                    "title": request.title,
                    "description": request.body,
                    "isDraft": request.draft,
                })),
            )
            .await?;
        if !value["pullRequestId"].is_u64() {
            bail!("Azure DevOps did not return the new pull request");
        }
        Ok(pull_request(repo, &value))
    }

    async fn threads(&self, pr: &PrRef) -> Result<Threads> {
        let value = self
            .send(
                &pr.repo,
                reqwest::Method::GET,
                &format!("/pullrequests/{}/threads", pr.number),
                &[],
                None,
            )
            .await?;
        Ok(threads(&value))
    }

    async fn reply(&self, pr: &PrRef, thread: &str, body: &str) -> Result<Comment> {
        if !thread.chars().all(|c| c.is_ascii_digit()) || thread.is_empty() {
            bail!("invalid Azure DevOps thread id");
        }
        let value = self
            .send(
                &pr.repo,
                reqwest::Method::POST,
                &format!("/pullrequests/{}/threads/{thread}/comments", pr.number),
                &[],
                Some(json!({"content": body, "parentCommentId": 1, "commentType": 1})),
            )
            .await?;
        Ok(comment(&value))
    }

    async fn search(&self, repo: &Repo, query: &PrQuery, limit: usize) -> Result<Vec<PullRequest>> {
        // Azure DevOps has no title search: filter the most recent ones
        // (newest first), and look a number up exactly.
        let status = match query {
            PrQuery::Newest => "active",
            _ => "all",
        };
        let value = self
            .send(
                repo,
                reqwest::Method::GET,
                "/pullrequests",
                &[("searchCriteria.status", status), ("$top", "100")],
                None,
            )
            .await?;
        let mut found: Vec<PullRequest> = value["value"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|node| pull_request(repo, node))
            .filter(|pr| query.matches(pr))
            .collect();
        if let PrQuery::Number(number) = query
            && !found.iter().any(|pr| pr.number == *number)
            && let Ok(node) = self
                .send(
                    repo,
                    reqwest::Method::GET,
                    &format!("/pullrequests/{number}"),
                    &[],
                    None,
                )
                .await
            // Pull request ids are shared across the organisation: keep it
            // only when it is this repository's.
            && node["pullRequestId"].as_u64() == Some(*number)
            && node["repository"]["name"]
                .as_str()
                .is_none_or(|name| name.eq_ignore_ascii_case(&repo.name))
        {
            found.insert(0, pull_request(repo, &node));
        }
        found.truncate(limit);
        Ok(found)
    }

    async fn comment(&self, pr: &PrRef, body: &str) -> Result<(String, Comment)> {
        let value = self.thread(pr, body, "active", Value::Null).await?;
        let thread = value["id"].as_u64().map(|id| id.to_string());
        Ok((thread.unwrap_or_default(), comment(&value["comments"][0])))
    }

    async fn inbox(&self, repos: &[Repo]) -> Result<Listed> {
        let me = self.me(&repos[0]).await?;
        let mut projects: Vec<Vec<&Repo>> = Vec::new();
        for repo in repos {
            match projects.iter_mut().find(|p| p[0].project == repo.project) {
                Some(project) => project.push(repo),
                None => projects.push(vec![repo]),
            }
        }
        let mut listed = Listed::default();
        let (mut review, mut mine) = (Vec::new(), Vec::new());
        let mut failed = None;
        let count = projects.len();
        let mut failures = 0;
        for project in &projects {
            let both = tokio::try_join!(
                self.open(project, "searchCriteria.reviewerId", &me),
                self.open(project, "searchCriteria.creatorId", &me),
            );
            match both {
                Ok((asked, created)) => {
                    listed.truncated |= asked.1 || created.1;
                    review.extend(asked.0.into_iter().filter(|(_, node)| awaits(node, &me)));
                    mine.extend(created.0);
                }
                Err(error) => {
                    failures += 1;
                    failed = Some(error);
                }
            }
        }
        // One project the user may not read does not hide the others.
        if let Some(error) = failed {
            if failures == count {
                return Err(error);
            }
            listed.problem = Some(error.to_string());
        }
        let split = review.len();
        let rows: Vec<PullRequest> = stream::iter(review.into_iter().chain(mine).enumerate())
            .map(|(index, (repo, node))| async move {
                let mut row = pull_request(&repo, &node);
                row.reviews = None;
                if index < INBOX_CHECKS {
                    let pr = PrRef {
                        repo,
                        number: row.number,
                    };
                    row.checks = self.checks(&pr, &node).await;
                }
                row
            })
            .buffered(6)
            .collect()
            .await;
        listed.review = rows;
        listed.mine = listed.review.split_off(split);
        Ok(listed)
    }

    async fn head(&self, pr: &PrRef) -> Result<Head> {
        let node = self.node(pr).await?;
        let mut details = pull_request(&pr.repo, &node);
        details.body = Some(text(&node, "description"));
        let source = node["forkSource"]["repository"].clone();
        let repo = match (source["name"].as_str(), source["project"]["name"].as_str()) {
            // A fork lives in the same organisation.
            (Some(name), Some(project)) => Repo {
                project: Some(project.to_owned()),
                name: name.to_owned(),
                ..pr.repo.clone()
            },
            _ if !node["forkSource"].is_null() => {
                bail!("Azure DevOps did not say which fork the pull request comes from")
            }
            _ => pr.repo.clone(),
        };
        let from = HeadRef::Branch {
            repo,
            branch: details.source_branch.clone(),
        };
        Ok(Head { details, from })
    }

    async fn review_target(&self, pr: &PrRef) -> Result<ReviewTarget> {
        let (node, me) = tokio::try_join!(self.node(pr), self.me(&pr.repo))?;
        let head = node["lastMergeSourceCommit"]["commitId"]
            .as_str()
            .ok_or_else(|| anyhow!("Azure DevOps did not say which commit is at its head"))?;
        Ok(ReviewTarget {
            id: me,
            head: head.to_owned(),
        })
    }

    async fn submit_review(
        &self,
        pr: &PrRef,
        target: &ReviewTarget,
        review: &NewReview<'_>,
    ) -> Result<Sent> {
        // A vote carries no text: the text is a comment, first, so that a
        // verdict never stands there without its reasons.
        if !review.body.is_empty() {
            // An approval's text asks for nothing: a policy that wants every
            // comment resolved must not hold the pull request for it.
            let status = match review.verdict {
                ReviewVerdict::Approve => "closed",
                _ => "active",
            };
            let value = self.thread(pr, review.body, status, Value::Null).await?;
            if !value["id"].is_u64() {
                return Err(http::unanswered("Azure DevOps did not confirm the comment"));
            }
        }
        let vote = match review.verdict {
            ReviewVerdict::Comment => return Ok(Sent::Whole),
            ReviewVerdict::Approve => 10,
            // "Waiting for the author".
            ReviewVerdict::RequestChanges => -5,
        };
        let voted = self
            .send(
                &pr.repo,
                reqwest::Method::PUT,
                &format!(
                    "/pullrequests/{}/reviewers/{}",
                    pr.number,
                    encode(&target.id)
                ),
                &[],
                Some(json!({"id": target.id, "vote": vote})),
            )
            .await;
        match voted {
            Ok(_) => Ok(Sent::Whole),
            Err(error) if review.body.is_empty() => Err(error),
            Err(error) => Ok(Sent::CommentOnly(error.to_string())),
        }
    }

    async fn set_resolved(&self, pr: &PrRef, thread: &str, resolved: bool) -> Result<()> {
        if !thread.chars().all(|c| c.is_ascii_digit()) || thread.is_empty() {
            bail!("invalid Azure DevOps thread id");
        }
        self.send(
            &pr.repo,
            reqwest::Method::PATCH,
            &format!("/pullrequests/{}/threads/{thread}", pr.number),
            &[],
            Some(json!({"status": if resolved { "fixed" } else { "active" }})),
        )
        .await?;
        Ok(())
    }

    async fn merge_options(&self, pr: &PrRef) -> Result<Option<MergeOptions>> {
        let node = self.node(pr).await?;
        let policies = self.policies(pr, &node).await;
        let checks = self
            .checks_with(pr, &node, policies.as_ref().ok().cloned())
            .await;
        merge_options(&node, policies.ok().as_deref(), checks.as_ref())
            .map(Some)
            .ok_or_else(|| anyhow!("Azure DevOps did not say how it can be merged"))
    }

    async fn merge(
        &self,
        pr: &PrRef,
        options: &MergeOptions,
        order: &MergeOrder<'_>,
    ) -> Result<()> {
        // What was chosen for it on Azure DevOps stays, as deleting the
        // branch. Never a way past the policies.
        let mut completion = match serde_json::from_str(&options.id) {
            Ok(Value::Object(chosen)) => Value::Object(chosen),
            _ => json!({}),
        };
        completion["mergeStrategy"] = json!(match order.method {
            MergeMethod::Merge => "noFastForward",
            MergeMethod::Squash => "squash",
            MergeMethod::Rebase => "rebase",
        });
        completion["bypassPolicy"] = json!(false);
        if order.later {
            let me = self.me(&pr.repo).await?;
            let node = self
                .change(
                    pr,
                    json!({"autoCompleteSetBy": {"id": me}, "completionOptions": completion}),
                )
                .await?;
            if node["autoCompleteSetBy"]["id"].as_str().is_none() && node["status"] != "completed" {
                return Err(http::unanswered("Azure DevOps did not confirm it"));
            }
            // Left to it, Azure DevOps does not look at the commit. One
            // pushed just before is not what the user agreed to.
            let node = self.node(pr).await.map_err(|error| {
                http::doubtful(format!("the commit it was left with is unknown: {error}"))
            })?;
            if node["status"] != "active" {
                return Ok(());
            }
            let head = self.tip(&pr.repo, &node).await.map_err(|error| {
                http::doubtful(format!("the commit it was left with is unknown: {error}"))
            })?;
            if !head.eq_ignore_ascii_case(order.commit) {
                self.cancel_merge(pr, options).await.map_err(|error| {
                    http::doubtful(format!(
                        "it was pushed to meanwhile, and not taken back: {error}"
                    ))
                })?;
                bail!("it was pushed to meanwhile");
            }
            return Ok(());
        }
        // Refused when a push came first.
        let mut node = self
            .change(
                pr,
                json!({
                    "status": "completed",
                    "lastMergeSourceCommit": {"commitId": order.commit},
                    "completionOptions": completion,
                }),
            )
            .await?;
        // The answer is that it began, not that it is done.
        for look in 0..=MERGE_LOOKS {
            if node["status"] == "completed" {
                return Ok(());
            }
            let failed = matches!(
                node["mergeStatus"].as_str(),
                Some("conflicts" | "rejectedByPolicy" | "failure")
            );
            if failed && look > 0 {
                let why = match node["mergeFailureMessage"].as_str() {
                    Some(why) if !why.trim().is_empty() => why,
                    _ => "a policy of the target branch, or a conflict",
                };
                bail!("Azure DevOps did not merge it: {why}");
            }
            if look < MERGE_LOOKS {
                tokio::time::sleep(MERGE_LOOK_AFTER).await;
                if let Ok(now) = self.node(pr).await {
                    node = now;
                }
            }
        }
        Err(http::unanswered("Azure DevOps is still merging it"))
    }

    async fn cancel_merge(&self, pr: &PrRef, _options: &MergeOptions) -> Result<()> {
        // Nobody's id is how it is taken back.
        let nobody = "00000000-0000-0000-0000-000000000000";
        self.change(pr, json!({"autoCompleteSetBy": {"id": nobody}}))
            .await?;
        Ok(())
    }

    async fn mark_ready(&self, pr: &PrRef, _options: &MergeOptions) -> Result<()> {
        let node = self.change(pr, json!({"isDraft": false})).await?;
        if node["isDraft"] != false {
            return Err(http::unanswered("Azure DevOps did not confirm the change"));
        }
        Ok(())
    }

    /// A check is a whole build here: its log is the one of the first step
    /// that failed.
    async fn check_log(&self, pr: &PrRef, id: &str, commit: &str, keep: usize) -> Result<Log> {
        let url = self.failed_build(&pr.repo, id, commit).await?;
        let timeline = self.build(&pr.repo, &format!("{url}/timeline")).await?;
        let (step, log) = failed_step(&timeline)
            .ok_or_else(|| anyhow!("Azure DevOps has no log of a step that failed in it"))?;
        let url = format!("{url}/logs/{log}");
        let request = || {
            self.client
                .get(&url)
                .query(&[("api-version", API_VERSION)])
                .header("Accept", "text/plain")
        };
        let (credentials, host) = (&self.credentials, &pr.repo.host);
        let tail = http::tail(credentials, Kind::AzureDevops, host, request, keep).await?;
        Ok(Log {
            tail,
            step: Some(step),
            ended: None,
        })
    }

    /// The jobs of the build that failed, in the same build.
    async fn rerun_check(&self, pr: &PrRef, id: &str, commit: &str) -> Result<()> {
        let url = self.failed_build(&pr.repo, id, commit).await?;
        http::json(&self.credentials, Kind::AzureDevops, &pr.repo.host, || {
            self.client
                .patch(&url)
                .query(&[("api-version", API_VERSION), ("retry", "true")])
                .json(&json!({}))
        })
        .await?;
        Ok(())
    }
}

/// The first step that failed and its log. Jobs and stages fail with their
/// steps; one that failed by itself (no agent, a timeout) has a log as well.
fn failed_step(timeline: &Value) -> Option<(String, u64)> {
    let records = || timeline["records"].as_array().into_iter().flatten();
    ["Task", "Job"].iter().find_map(|kind| {
        records()
            .filter(|r| r["type"] == *kind && r["result"] == "failed")
            .filter_map(|r| Some((r, r["log"]["id"].as_u64()?)))
            .min_by_key(|(r, _)| text(r, "startTime"))
            .map(|(r, log)| (text(r, "name"), log))
    })
}

/// What can be done with the pull request `node`. Azure DevOps does not say
/// what the user may do, only refuses it.
fn merge_options(
    node: &Value,
    policies: Option<&[Value]>,
    checks: Option<&Checks>,
) -> Option<MergeOptions> {
    const STRATEGY: &str = "fa4e907d-c16b-4a4c-9dfa-4916e5d171ab";
    let strategy = |policy: &Value| {
        policy["configuration"]["type"]["id"]
            .as_str()
            .is_some_and(|id| id.eq_ignore_ascii_case(STRATEGY))
    };
    let in_force: Vec<&Value> = policies
        .unwrap_or_default()
        .iter()
        .filter(|policy| {
            let configuration = &policy["configuration"];
            configuration["isEnabled"] != false
                && configuration["isDeleted"] != true
                && configuration["isBlocking"] == true
                && policy["status"] != "notApplicable"
        })
        .collect();
    let blocked = in_force
        .iter()
        .any(|policy| !strategy(policy) && policy["status"] != "approved");
    let state = match (node["status"].as_str()?, node["mergeStatus"].as_str()) {
        ("completed" | "abandoned", _) => MergeState::Ended,
        _ if node["isDraft"] == true => MergeState::Draft,
        (_, Some("conflicts")) => MergeState::Conflicts,
        _ if blocked => MergeState::Blocked,
        (_, Some("succeeded")) => match checks.map(|checks| checks.state) {
            None | Some(CheckState::Passing | CheckState::None) => MergeState::Ready,
            Some(_) => MergeState::Checks,
        },
        (_, Some("rejectedByPolicy" | "failure")) => MergeState::Blocked,
        _ => MergeState::Unknown,
    };
    let method = |name: Option<&str>| match name {
        Some("noFastForward") => Some(MergeMethod::Merge),
        Some("squash") => Some(MergeMethod::Squash),
        Some("rebase") => Some(MergeMethod::Rebase),
        _ => None,
    };
    let chosen = &node["completionOptions"];
    let usual = method(chosen["mergeStrategy"].as_str());
    let mut methods: Vec<MergeMethod> = [
        ("allowNoFastForward", MergeMethod::Merge),
        ("allowSquash", MergeMethod::Squash),
        ("allowRebase", MergeMethod::Rebase),
    ]
    .into_iter()
    .filter(|(allowed, method)| {
        in_force.iter().filter(|p| strategy(p)).all(|policy| {
            let settings = &policy["configuration"]["settings"];
            // What the policy was before it had a choice for each.
            settings[*allowed] == true
                || (settings["useSquashMerge"] == true && *method == MergeMethod::Squash)
        })
    })
    .map(|(_, method)| method)
    .collect();
    methods.sort_by_key(|method| Some(*method) != usual);
    let by = &node["autoCompleteSetBy"];
    let scheduled = (state != MergeState::Ended && by["id"].is_string()).then(|| Scheduled {
        method: usual,
        by: text(by, "displayName"),
    });
    let schedule_problem = (state == MergeState::Checks)
        .then_some("Azure DevOps only waits for required policies, and all of these are met.");
    Some(MergeOptions {
        id: chosen.to_string(),
        head: node["lastMergeSourceCommit"]["commitId"]
            .as_str()?
            .to_owned(),
        target: branch(node["targetRefName"].as_str()?),
        state,
        merged: node["status"] == "completed",
        can_schedule: state == MergeState::Blocked && scheduled.is_none() && !methods.is_empty(),
        methods,
        schedule_problem: schedule_problem.map(str::to_owned),
        scheduled,
        push_cancels: false,
        queue: false,
        can_mark_ready: state == MergeState::Draft,
    })
}

fn text(node: &Value, key: &str) -> String {
    node[key].as_str().unwrap_or_default().to_owned()
}

fn branch(reference: &str) -> String {
    reference
        .strip_prefix("refs/heads/")
        .unwrap_or(reference)
        .to_owned()
}

fn pull_request(repo: &Repo, node: &Value) -> PullRequest {
    let number = node["pullRequestId"].as_u64().unwrap_or_default();
    let state = match node["status"].as_str() {
        Some("completed") => State::Merged,
        Some("abandoned") => State::Closed,
        _ if node["isDraft"] == true => State::Draft,
        _ => State::Open,
    };
    PullRequest {
        provider: Kind::AzureDevops,
        url: repo.pull_request_url(number),
        repo: repo.display(),
        number,
        title: text(node, "title"),
        state,
        source_branch: branch(node["sourceRefName"].as_str().unwrap_or_default()),
        target_branch: branch(node["targetRefName"].as_str().unwrap_or_default()),
        author: node["createdBy"]["displayName"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        created_at: node["creationDate"].as_str().map(str::to_owned),
        // When it was completed or abandoned.
        merged_at: node["closedDate"]
            .as_str()
            .filter(|_| state == State::Merged)
            .map(str::to_owned),
        head_commit: node["lastMergeSourceCommit"]["commitId"]
            .as_str()
            .map(str::to_owned),
        body: None,
        review_decision: decision(node),
        reviews: node["reviewers"]
            .as_array()
            .map(|reviewers| reviewers.iter().filter_map(vote).collect()),
        reviews_truncated: false,
        checks: None,
        mergeable: match node["mergeStatus"].as_str() {
            Some("succeeded") => Some(Mergeable::Clean),
            Some("conflicts") => Some(Mergeable::Conflicts),
            _ => None,
        },
    }
}

/// A reviewer's vote. A team's vote repeats its members' and is left out.
fn vote(reviewer: &Value) -> Option<Review> {
    let vote = reviewer["vote"].as_i64()?;
    let verdict = match vote {
        5 | 10 => Verdict::Approved,
        -5 | -10 => Verdict::ChangesRequested,
        _ => return None,
    };
    if reviewer["isContainer"] == true {
        return None;
    }
    Some(Review {
        id: format!("{}:{vote}", reviewer["id"].as_str()?),
        author: text(reviewer, "displayName"),
        verdict,
        body: String::new(),
        submitted_at: None,
        url: None,
    })
}

fn decision(node: &Value) -> Option<Decision> {
    let reviewers = node["reviewers"].as_array()?;
    let vote = |reviewer: &Value| reviewer["vote"].as_i64().unwrap_or_default();
    if reviewers.iter().any(|r| vote(r) < 0) {
        Some(Decision::ChangesRequested)
    } else if reviewers
        .iter()
        .any(|r| r["isRequired"] == true && vote(r) <= 0)
    {
        Some(Decision::ReviewRequired)
    } else if reviewers.iter().any(|r| vote(r) > 0) {
        Some(Decision::Approved)
    } else {
        None
    }
}

/// `me` is asked for a review of `node` and has not voted on it.
fn awaits(node: &Value, me: &str) -> bool {
    let asked = node["reviewers"].as_array().into_iter().flatten().any(|r| {
        r["id"]
            .as_str()
            .is_some_and(|id| id.eq_ignore_ascii_case(me))
            && r["vote"].as_i64().unwrap_or_default() == 0
            && r["hasDeclined"] != true
    });
    let own = node["createdBy"]["id"]
        .as_str()
        .is_some_and(|id| id.eq_ignore_ascii_case(me));
    asked && !own
}

/// The id of the build a results page shows.
fn build_id(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    url.query_pairs()
        .find(|(key, _)| key.eq_ignore_ascii_case("buildId"))
        .map(|(_, id)| id.into_owned())
}

/// A build or status policy's evaluation; the others (reviewers, linked work
/// items, resolved comments) are not CI.
fn policy_check(policy: &Value, head: &str, builds: &str) -> Option<(Check, Outcome)> {
    const BUILD: &str = "0609b952-1397-4640-95ec-e00a01b2c241";
    const STATUS: &str = "cbdc66da-9728-4af8-aada-9a5a32e4a226";
    let configuration = &policy["configuration"];
    let kind = configuration["type"]["id"].as_str()?;
    if !(kind.eq_ignore_ascii_case(BUILD) || kind.eq_ignore_ascii_case(STATUS))
        || configuration["isEnabled"] == false
        || configuration["isDeleted"] == true
    {
        return None;
    }
    let settings = &configuration["settings"];
    let context = &policy["context"];
    // An earlier push's build: this commit's is still to come.
    let stale = context["buildIsNotCurrent"] == true
        || context["lastMergeSourceCommitId"]
            .as_str()
            .is_some_and(|commit| commit != head);
    let outcome = match policy["status"].as_str()? {
        "notApplicable" => return None,
        _ if stale => Outcome::Pending,
        "approved" => Outcome::Passed,
        "rejected" | "broken" => Outcome::Failed,
        _ => Outcome::Pending,
    };
    let name = [
        &settings["displayName"],
        &settings["defaultDisplayName"],
        &context["buildDefinitionName"],
        &settings["statusName"],
        &configuration["type"]["displayName"],
    ]
    .into_iter()
    .find_map(|name| name.as_str().filter(|n| !n.trim().is_empty()))
    .unwrap_or("Policy");
    let check = Check {
        name: name.to_owned(),
        url: context["buildId"]
            .as_u64()
            .map(|id| format!("{builds}{id}")),
        id: context["buildId"].as_u64().map(|id| id.to_string()),
        run: policy["completedDate"].as_str().map(str::to_owned),
    };
    Some((check, outcome))
}

fn commit_status(status: &Value) -> Option<(Check, Outcome)> {
    let outcome = match status["state"].as_str()? {
        "succeeded" | "partiallySucceeded" => Outcome::Passed,
        "failed" | "error" => Outcome::Failed,
        "notApplicable" => return None,
        _ => Outcome::Pending,
    };
    let check = Check {
        name: status["context"]["name"]
            .as_str()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or("Status")
            .to_owned(),
        url: status["targetUrl"].as_str().map(str::to_owned),
        id: status["targetUrl"]
            .as_str()
            .filter(|url| url.contains("/_build/"))
            .and_then(build_id)
            .filter(|id| !id.is_empty() && id.len() < 20 && id.bytes().all(|b| b.is_ascii_digit())),
        run: status["id"].as_u64().map(|id| id.to_string()),
    };
    Some((check, outcome))
}

fn comment(node: &Value) -> Comment {
    Comment {
        id: node["id"]
            .as_u64()
            .map(|id| id.to_string())
            .unwrap_or_default(),
        author: node["author"]["displayName"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        body: text(node, "content"),
        created_at: node["publishedDate"].as_str().map(str::to_owned),
        url: None,
    }
}

fn threads(value: &Value) -> Threads {
    let threads = value["value"]
        .as_array()
        .map(|threads| {
            threads
                .iter()
                .filter(|t| t["isDeleted"] != true)
                .filter_map(|thread| {
                    let comments: Vec<Comment> = thread["comments"]
                        .as_array()?
                        .iter()
                        .filter(|c| c["isDeleted"] != true && c["commentType"] != "system")
                        .map(comment)
                        .collect();
                    if comments.is_empty() {
                        return None;
                    }
                    let status = thread["status"].as_str().unwrap_or("unknown");
                    let context = &thread["threadContext"];
                    Some(Thread {
                        id: thread["id"].as_u64()?.to_string(),
                        path: context["filePath"]
                            .as_str()
                            .map(|p| p.trim_start_matches('/').to_owned()),
                        line: context["rightFileStart"]["line"]
                            .as_u64()
                            .or_else(|| context["leftFileStart"]["line"].as_u64()),
                        resolvable: status != "unknown",
                        resolved: matches!(status, "fixed" | "wontFix" | "closed" | "byDesign"),
                        outdated: false,
                        comments,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Threads {
        threads,
        truncated: false,
    }
}
