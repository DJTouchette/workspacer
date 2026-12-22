//! GitHub through its GraphQL API: one query shape for pull requests, review
//! threads (which carry resolution, unlike REST review comments) and the
//! general conversation.
//!
//! Reviews, checks and mergeability are extras: a token without permission
//! for one, or an Enterprise server that does not know a field, costs that
//! part and nothing else.
use super::{
    GitProvider, NewPullRequest, PrQuery,
    credentials::Credentials,
    http,
    model::{
        Check, Checks, Comment, Decision, Mergeable, Outcome, PullRequest, Reading, Review, State,
        Thread, Threads, Verdict, decide,
    },
    remote::{Kind, PrRef, Repo},
};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::sync::Arc;

/// The id the general conversation answers to as a thread.
pub(crate) const CONVERSATION: &str = "conversation";

const PR_FIELDS: &str =
    "id number title url state isDraft headRefName baseRefName author { login }";
const COMMENT_FIELDS: &str = "id author { login } body createdAt url";
/// The parts of a pull request that may be missing, by their first field.
const EXTRAS: [&str; 5] = ["body", "reviewDecision", "mergeable", "reviews", "commits"];
const CHECK_FIELDS: &str = "pageInfo{hasNextPage endCursor} nodes{__typename \
     ... on CheckRun{name status conclusion detailsUrl startedAt \
     checkSuite{workflowRun{event workflow{name}}}} \
     ... on StatusContext{context state targetUrl}}";
/// Pages of 100 checks read before giving up on seeing them all.
const CHECK_PAGES: usize = 10;

fn extra_fields() -> String {
    format!(
        "body reviewDecision mergeable \
         reviews(last:100){{pageInfo{{hasPreviousPage}} nodes{{id state body submittedAt url author{{login}}}}}} \
         commits(last:1){{nodes{{commit{{oid statusCheckRollup{{contexts(first:100){{{CHECK_FIELDS}}}}}}}}}}}"
    )
}

/// The newest of each: what is new to an agent is at the end.
fn thread_fields() -> String {
    format!(
        "reviewThreads(last:100){{pageInfo{{hasPreviousPage}} nodes{{id isResolved isOutdated path line originalLine comments(last:100){{pageInfo{{hasPreviousPage}} nodes{{{COMMENT_FIELDS}}}}}}}}} comments(last:100){{pageInfo{{hasPreviousPage}} nodes{{{COMMENT_FIELDS}}}}}"
    )
}

pub(crate) struct GitHub {
    client: reqwest::Client,
    credentials: Arc<Credentials>,
    /// Tests point every host at a local server.
    api: Option<String>,
}

impl GitHub {
    pub(crate) fn new(credentials: Arc<Credentials>, api: Option<String>) -> Self {
        Self {
            client: http::client(),
            credentials,
            api,
        }
    }

    fn endpoint(&self, host: &str) -> String {
        match &self.api {
            Some(api) => format!("{api}/graphql"),
            None if host == "github.com" => "https://api.github.com/graphql".into(),
            None => format!("https://{host}/api/graphql"),
        }
    }

    /// The whole answer: a GraphQL answer can carry data and errors both.
    async fn ask(&self, host: &str, query: &str, variables: Value) -> Result<Value> {
        let endpoint = self.endpoint(host);
        let body = json!({"query": query, "variables": variables});
        http::json(&self.credentials, Kind::Github, host, || {
            self.client.post(&endpoint).json(&body)
        })
        .await
    }

    async fn query(&self, host: &str, query: &str, variables: Value) -> Result<Value> {
        let mut reply = self.ask(host, query, variables).await?;
        if let Some(error) = errors(&reply).first() {
            bail!("{}", message(error));
        }
        Ok(reply["data"].take())
    }

    /// `pr` with `fields` and what can be read of the extras. The names of
    /// the extras the server refused come with it.
    async fn node(&self, pr: &PrRef, fields: &str) -> Result<(Value, Vec<String>)> {
        let query = |fields: &str| {
            format!(
                "query($owner:String!,$name:String!,$number:Int!){{repository(owner:$owner,name:$name){{pullRequest(number:$number){{{fields}}}}}}}"
            )
        };
        let variables = json!({"owner": pr.repo.owner, "name": pr.repo.name, "number": pr.number});
        let missing = || {
            anyhow!(
                "GitHub has no pull request #{} in {}",
                pr.number,
                pr.repo.display()
            )
        };
        let full = query(&format!("{fields} {}", extra_fields()));
        let mut reply = self.ask(&pr.repo.host, &full, variables.clone()).await?;
        let node = reply["data"]["repository"]["pullRequest"].take();
        let errors = errors(&reply);
        let refused: Option<Vec<String>> = errors
            .iter()
            .map(|error| {
                let part = error["path"][2].as_str()?;
                EXTRAS.contains(&part).then(|| part.to_owned())
            })
            .collect();
        match refused {
            Some(refused) if !node.is_null() => return Ok((node, refused)),
            Some(refused) if refused.is_empty() => return Err(missing()),
            _ => {}
        }
        if let Some(error) = errors
            .iter()
            .find(|e| matches!(e["type"].as_str(), Some("NOT_FOUND" | "RATE_LIMITED")))
        {
            bail!("{}", message(error));
        }
        // The server refused the question itself: ask only what every
        // server knows.
        let mut data = self.query(&pr.repo.host, &query(fields), variables).await?;
        let node = data["repository"]["pullRequest"].take();
        if node.is_null() {
            return Err(missing());
        }
        Ok((node, EXTRAS.map(str::to_owned).to_vec()))
    }

    /// The details in `node`, with the rest of a long list of checks.
    async fn details(&self, pr: &PrRef, node: &Value, refused: &[String]) -> PullRequest {
        let mut details = pull_request(&pr.repo, node);
        let given = |part: &str| !refused.iter().any(|r| r == part);
        if given("body") {
            details.body = node["body"].as_str().map(str::to_owned);
        }
        details.mergeable = match node["mergeable"].as_str() {
            Some("MERGEABLE") => Some(Mergeable::Clean),
            Some("CONFLICTING") => Some(Mergeable::Conflicts),
            _ => None,
        };
        if given("reviews")
            && let Some(nodes) = node["reviews"]["nodes"].as_array()
        {
            details.reviews = Some(nodes.iter().filter_map(review).collect());
            details.reviews_truncated = node["reviews"]["pageInfo"]["hasPreviousPage"] == true;
        }
        details.review_decision = match node["reviewDecision"].as_str() {
            Some("APPROVED") => Some(Decision::Approved),
            Some("CHANGES_REQUESTED") => Some(Decision::ChangesRequested),
            Some("REVIEW_REQUIRED") => Some(Decision::ReviewRequired),
            _ => details.reviews.as_deref().and_then(decide),
        };
        if given("commits") {
            details.checks = self
                .checks(pr, &node["commits"]["nodes"][0]["commit"])
                .await;
        }
        details
    }

    async fn checks(&self, pr: &PrRef, commit: &Value) -> Option<Checks> {
        let oid = commit["oid"].as_str()?.to_owned();
        let mut contexts = commit["statusCheckRollup"]["contexts"].clone();
        let mut nodes: Vec<Value> = Vec::new();
        for page in 1.. {
            if let Some(more) = contexts["nodes"].as_array_mut() {
                nodes.append(more);
            }
            if contexts["pageInfo"]["hasNextPage"] != true {
                return Some(Checks::new(oid, latest(&nodes), false));
            }
            if page == CHECK_PAGES {
                break;
            }
            let after = contexts["pageInfo"]["endCursor"].clone();
            let next = self
                .query(
                    &pr.repo.host,
                    &format!("query($owner:String!,$name:String!,$number:Int!,$after:String){{repository(owner:$owner,name:$name){{pullRequest(number:$number){{commits(last:1){{nodes{{commit{{oid statusCheckRollup{{contexts(first:100,after:$after){{{CHECK_FIELDS}}}}}}}}}}}}}}}}}"),
                    json!({"owner": pr.repo.owner, "name": pr.repo.name, "number": pr.number, "after": after}),
                )
                .await;
            let Ok(mut next) = next else { break };
            let commit = &mut next["repository"]["pullRequest"]["commits"]["nodes"][0]["commit"];
            // Pushed to meanwhile: the rest would be another commit's.
            if commit["oid"] != *oid {
                break;
            }
            contexts = commit["statusCheckRollup"]["contexts"].take();
        }
        Some(Checks::new(oid, latest(&nodes), true))
    }

    fn repo_vars(repo: &Repo) -> Value {
        json!({"owner": repo.owner, "name": repo.name})
    }

    async fn node_id(&self, pr: &PrRef) -> Result<String> {
        let data = self
            .query(
                &pr.repo.host,
                "query($owner:String!,$name:String!,$number:Int!){repository(owner:$owner,name:$name){pullRequest(number:$number){id}}}",
                json!({"owner": pr.repo.owner, "name": pr.repo.name, "number": pr.number}),
            )
            .await?;
        data["repository"]["pullRequest"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("GitHub has no pull request #{}", pr.number))
    }
}

impl GitProvider for GitHub {
    async fn pull_request(&self, pr: &PrRef) -> Result<PullRequest> {
        let (node, refused) = self.node(pr, PR_FIELDS).await?;
        Ok(self.details(pr, &node, &refused).await)
    }

    async fn read(&self, pr: &PrRef) -> Result<Reading> {
        let (node, refused) = self
            .node(pr, &format!("{PR_FIELDS} {}", thread_fields()))
            .await?;
        Ok(Reading {
            details: Some(self.details(pr, &node, &refused).await),
            threads: threads(&node),
        })
    }

    async fn for_branch(&self, repo: &Repo, branch: &str) -> Result<Option<PullRequest>> {
        let mut variables = Self::repo_vars(repo);
        variables["branch"] = json!(branch);
        // `headRefName` matches a fork's branch of the same name too (every
        // fork has its `patch-1` and `dev`): only a pull request whose head
        // is this repository's own branch is the branch's.
        let data = self
            .query(
                &repo.host,
                &format!("query($owner:String!,$name:String!,$branch:String!){{repository(owner:$owner,name:$name){{pullRequests(headRefName:$branch,first:20,states:[OPEN],orderBy:{{field:UPDATED_AT,direction:DESC}}){{nodes{{{PR_FIELDS} isCrossRepository headRepositoryOwner {{ login }}}}}}}}}}"),
                variables,
            )
            .await?;
        Ok(data["repository"]["pullRequests"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|node| same_repository(repo, node))
            .map(|node| pull_request(repo, node)))
    }

    async fn threads(&self, pr: &PrRef) -> Result<Threads> {
        let data = self
            .query(
                &pr.repo.host,
                &format!("query($owner:String!,$name:String!,$number:Int!){{repository(owner:$owner,name:$name){{pullRequest(number:$number){{{}}}}}}}", thread_fields()),
                json!({"owner": pr.repo.owner, "name": pr.repo.name, "number": pr.number}),
            )
            .await?;
        let node = &data["repository"]["pullRequest"];
        if node.is_null() {
            bail!(
                "GitHub has no pull request #{} in {}",
                pr.number,
                pr.repo.display()
            );
        }
        Ok(threads(node))
    }

    async fn reply(&self, pr: &PrRef, thread: &str, body: &str) -> Result<Comment> {
        if thread == CONVERSATION {
            return Ok(self.comment(pr, body).await?.1);
        }
        let data = self
            .query(
                &pr.repo.host,
                &format!("mutation($thread:ID!,$body:String!){{addPullRequestReviewThreadReply(input:{{pullRequestReviewThreadId:$thread,body:$body}}){{comment{{{COMMENT_FIELDS}}}}}}}"),
                json!({"thread": thread, "body": body}),
            )
            .await?;
        Ok(comment(&data["addPullRequestReviewThreadReply"]["comment"]))
    }

    async fn search(&self, repo: &Repo, query: &PrQuery, limit: usize) -> Result<Vec<PullRequest>> {
        // The repository qualifier comes first; the words cannot add another
        // (PrQuery keeps no `:` or quotes).
        let own = format!("{}/{}", repo.owner, repo.name);
        let mut terms = format!("repo:{own} is:pr sort:updated-desc");
        if let PrQuery::Text(words) = query {
            terms.push_str(" in:title ");
            terms.push_str(words);
        }
        // A number is matched against recent pull requests, and looked up
        // exactly so an old one is still found.
        let first = match query {
            PrQuery::Number(_) => 100,
            _ => limit.clamp(1, 50),
        };
        let data = self
            .query(
                &repo.host,
                &format!("query($q:String!,$first:Int!){{search(query:$q,type:ISSUE,first:$first){{nodes{{... on PullRequest{{{PR_FIELDS} repository{{nameWithOwner}}}}}}}}}}"),
                json!({"q": terms, "first": first}),
            )
            .await?;
        let mut found: Vec<PullRequest> = data["search"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|node| node["number"].is_u64())
            // Whatever the search matched, only this repository's.
            .filter(|node| {
                node["repository"]["nameWithOwner"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(&own))
            })
            .map(|node| pull_request(repo, node))
            // GitHub matched title words itself (with stemming); a number is
            // matched here.
            .filter(|pr| !matches!(query, PrQuery::Number(_)) || query.matches(pr))
            .collect();
        if let PrQuery::Number(number) = query
            && !found.iter().any(|pr| pr.number == *number)
            && let Ok(exact) = self
                .pull_request(&PrRef {
                    repo: repo.clone(),
                    number: *number,
                })
                .await
        {
            found.insert(0, exact.brief());
        }
        found.truncate(limit);
        Ok(found)
    }

    async fn comment(&self, pr: &PrRef, body: &str) -> Result<(String, Comment)> {
        let subject = self.node_id(pr).await?;
        let data = self
            .query(
                &pr.repo.host,
                &format!("mutation($subject:ID!,$body:String!){{addComment(input:{{subjectId:$subject,body:$body}}){{commentEdge{{node{{{COMMENT_FIELDS}}}}}}}}}"),
                json!({"subject": subject, "body": body}),
            )
            .await?;
        Ok((
            CONVERSATION.into(),
            comment(&data["addComment"]["commentEdge"]["node"]),
        ))
    }

    async fn set_resolved(&self, pr: &PrRef, thread: &str, resolved: bool) -> Result<()> {
        if thread == CONVERSATION {
            bail!("the pull request's conversation cannot be resolved");
        }
        let mutation = if resolved {
            "resolveReviewThread"
        } else {
            "unresolveReviewThread"
        };
        self.query(
            &pr.repo.host,
            &format!("mutation($thread:ID!){{{mutation}(input:{{threadId:$thread}}){{thread{{id isResolved}}}}}}"),
            json!({"thread": thread}),
        )
        .await?;
        Ok(())
    }

    async fn default_branch(&self, repo: &Repo) -> Result<Option<String>> {
        let data = self
            .query(
                &repo.host,
                "query($owner:String!,$name:String!){repository(owner:$owner,name:$name){defaultBranchRef{name}}}",
                Self::repo_vars(repo),
            )
            .await?;
        Ok(data["repository"]["defaultBranchRef"]["name"]
            .as_str()
            .filter(|name| !name.is_empty())
            .map(str::to_owned))
    }

    async fn create(&self, repo: &Repo, request: &NewPullRequest<'_>) -> Result<PullRequest> {
        let data = self
            .query(
                &repo.host,
                "query($owner:String!,$name:String!){repository(owner:$owner,name:$name){id}}",
                Self::repo_vars(repo),
            )
            .await?;
        let id = data["repository"]["id"]
            .as_str()
            .ok_or_else(|| anyhow!("GitHub has no repository {}", repo.display()))?;
        let data = self
            .query(
                &repo.host,
                &format!("mutation($repo:ID!,$base:String!,$head:String!,$title:String!,$body:String!,$draft:Boolean!){{createPullRequest(input:{{repositoryId:$repo,baseRefName:$base,headRefName:$head,title:$title,body:$body,draft:$draft}}){{pullRequest{{{PR_FIELDS}}}}}}}"),
                json!({
                    "repo": id,
                    "base": request.base,
                    "head": request.head,
                    "title": request.title,
                    "body": request.body,
                    "draft": request.draft,
                }),
            )
            .await?;
        let node = &data["createPullRequest"]["pullRequest"];
        if !node["number"].is_u64() {
            bail!("GitHub did not return the new pull request");
        }
        Ok(pull_request(repo, node))
    }
}

fn errors(reply: &Value) -> &[Value] {
    reply["errors"].as_array().map_or(&[], Vec::as_slice)
}

fn message(error: &Value) -> String {
    format!(
        "GitHub: {}",
        error["message"].as_str().unwrap_or("request failed")
    )
}

/// Whether a pull request's head branch lives in `repo` itself rather than
/// in a fork.
fn same_repository(repo: &Repo, node: &Value) -> bool {
    node["isCrossRepository"] == false
        || node["headRepositoryOwner"]["login"]
            .as_str()
            .is_some_and(|owner| owner.eq_ignore_ascii_case(&repo.owner))
}

fn login(node: &Value) -> String {
    node["author"]["login"]
        .as_str()
        .unwrap_or("ghost")
        .to_owned()
}

fn text(node: &Value, key: &str) -> String {
    node[key].as_str().unwrap_or_default().to_owned()
}

fn pull_request(repo: &Repo, node: &Value) -> PullRequest {
    let state = match node["state"].as_str() {
        Some("MERGED") => State::Merged,
        Some("CLOSED") => State::Closed,
        _ if node["isDraft"] == true => State::Draft,
        _ => State::Open,
    };
    let number = node["number"].as_u64().unwrap_or_default();
    PullRequest {
        provider: Kind::Github,
        url: node["url"]
            .as_str()
            .map_or_else(|| repo.pull_request_url(number), str::to_owned),
        repo: repo.display(),
        number,
        title: text(node, "title"),
        state,
        source_branch: text(node, "headRefName"),
        target_branch: text(node, "baseRefName"),
        author: login(node),
        body: None,
        review_decision: None,
        reviews: None,
        reviews_truncated: false,
        checks: None,
        mergeable: None,
    }
}

/// A submitted review; None for the viewer's own unsent one.
fn review(node: &Value) -> Option<Review> {
    let verdict = match node["state"].as_str()? {
        "APPROVED" => Verdict::Approved,
        "CHANGES_REQUESTED" => Verdict::ChangesRequested,
        "COMMENTED" => Verdict::Commented,
        "DISMISSED" => Verdict::Dismissed,
        _ => return None,
    };
    Some(Review {
        id: node["id"].as_str()?.to_owned(),
        author: login(node),
        verdict,
        body: text(node, "body"),
        submitted_at: node["submittedAt"].as_str().map(str::to_owned),
        url: node["url"].as_str().map(str::to_owned),
    })
}

/// Each check's last run: a workflow that ran again for the same commit and
/// event leaves its earlier runs in the list.
fn latest(nodes: &[Value]) -> Vec<(Check, Outcome)> {
    let mut found: Vec<(&Value, Check, Outcome)> = Vec::new();
    for node in nodes {
        let (check, outcome) = check(node);
        let run = &node["checkSuite"]["workflowRun"];
        let again = found.iter().position(|(other, earlier, _)| {
            !run.is_null()
                && other["checkSuite"]["workflowRun"]["event"] == run["event"]
                && earlier.name == check.name
        });
        match again {
            Some(at) if node["startedAt"].as_str() < found[at].0["startedAt"].as_str() => {}
            Some(at) => found[at] = (node, check, outcome),
            None => found.push((node, check, outcome)),
        }
    }
    found.into_iter().map(|(_, c, o)| (c, o)).collect()
}

fn check(node: &Value) -> (Check, Outcome) {
    if node["__typename"] == "StatusContext" {
        let outcome = match node["state"].as_str() {
            Some("SUCCESS") => Outcome::Passed,
            Some("FAILURE" | "ERROR") => Outcome::Failed,
            _ => Outcome::Pending,
        };
        let check = Check {
            name: text(node, "context"),
            url: node["targetUrl"].as_str().map(str::to_owned),
        };
        return (check, outcome);
    }
    let outcome = match (node["status"].as_str(), node["conclusion"].as_str()) {
        (Some("COMPLETED"), Some("SUCCESS" | "NEUTRAL" | "SKIPPED")) => Outcome::Passed,
        (Some("COMPLETED"), Some("FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE")) => Outcome::Failed,
        (Some("COMPLETED" | "WAITING"), _) => Outcome::Stopped,
        _ => Outcome::Pending,
    };
    let name = text(node, "name");
    let check = Check {
        name: match node["checkSuite"]["workflowRun"]["workflow"]["name"].as_str() {
            Some(workflow) => format!("{workflow} / {name}"),
            None => name,
        },
        url: node["detailsUrl"].as_str().map(str::to_owned),
    };
    (check, outcome)
}

fn comment(node: &Value) -> Comment {
    Comment {
        id: text(node, "id"),
        author: login(node),
        body: text(node, "body"),
        created_at: node["createdAt"].as_str().map(str::to_owned),
        url: node["url"].as_str().map(str::to_owned),
    }
}

fn comments(connection: &Value) -> Vec<Comment> {
    connection["nodes"]
        .as_array()
        .map(|nodes| nodes.iter().map(comment).collect())
        .unwrap_or_default()
}

/// Older items exist than the ones asked for.
fn more(connection: &Value) -> bool {
    connection["pageInfo"]["hasPreviousPage"] == true
}

fn threads(node: &Value) -> Threads {
    let review = &node["reviewThreads"];
    let conversation = &node["comments"];
    let mut threads: Vec<Thread> = review["nodes"]
        .as_array()
        .map(|nodes| {
            nodes
                .iter()
                .map(|thread| Thread {
                    id: text(thread, "id"),
                    path: thread["path"].as_str().map(str::to_owned),
                    line: thread["line"]
                        .as_u64()
                        .or_else(|| thread["originalLine"].as_u64()),
                    resolvable: true,
                    resolved: thread["isResolved"] == true,
                    outdated: thread["isOutdated"] == true,
                    comments: comments(&thread["comments"]),
                })
                .collect()
        })
        .unwrap_or_default();
    let general = comments(conversation);
    if !general.is_empty() {
        threads.insert(
            0,
            Thread {
                id: CONVERSATION.into(),
                path: None,
                line: None,
                resolvable: false,
                resolved: false,
                outdated: false,
                comments: general,
            },
        );
    }
    Threads {
        threads,
        truncated: more(review)
            || more(conversation)
            || review["nodes"]
                .as_array()
                .is_some_and(|threads| threads.iter().any(|t| more(&t["comments"]))),
    }
}
