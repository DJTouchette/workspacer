//! GitHub through its GraphQL API: one query shape for pull requests, review
//! threads (which carry resolution, unlike REST review comments) and the
//! general conversation.
use super::{
    GitProvider, NewPullRequest, PrQuery,
    credentials::Credentials,
    http,
    model::{Comment, PullRequest, State, Thread, Threads},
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

    async fn query(&self, host: &str, query: &str, variables: Value) -> Result<Value> {
        let endpoint = self.endpoint(host);
        let body = json!({"query": query, "variables": variables});
        let reply = http::json(&self.credentials, Kind::Github, host, || {
            self.client.post(&endpoint).json(&body)
        })
        .await?;
        if let Some(error) = reply["errors"].as_array().and_then(|e| e.first()) {
            bail!(
                "GitHub: {}",
                error["message"].as_str().unwrap_or("request failed")
            );
        }
        Ok(reply["data"].clone())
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
        let data = self
            .query(
                &pr.repo.host,
                &format!("query($owner:String!,$name:String!,$number:Int!){{repository(owner:$owner,name:$name){{pullRequest(number:$number){{{PR_FIELDS}}}}}}}"),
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
        Ok(pull_request(&pr.repo, node))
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
                &format!("query($owner:String!,$name:String!,$number:Int!){{repository(owner:$owner,name:$name){{pullRequest(number:$number){{reviewThreads(first:100){{pageInfo{{hasNextPage}} nodes{{id isResolved isOutdated path line originalLine comments(first:100){{nodes{{{COMMENT_FIELDS}}}}}}}}} comments(first:100){{pageInfo{{hasNextPage}} nodes{{{COMMENT_FIELDS}}}}}}}}}}}"),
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
            found.insert(0, exact);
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
    }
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
        truncated: review["pageInfo"]["hasNextPage"] == true
            || conversation["pageInfo"]["hasNextPage"] == true,
    }
}
