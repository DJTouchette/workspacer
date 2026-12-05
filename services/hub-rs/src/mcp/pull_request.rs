//! The pull request tools: the caller's session (or `sessionId`) names the
//! linked pull request, so an agent never has to carry its URL around.
use crate::client::Client;
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use workspacer_kernel::{SessionId, methods};

/// The fields every pull request tool reads before its own.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Target {
    #[serde(deserialize_with = "crate::runtime::params::lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "crate::runtime::params::lenient")]
    include_resolved: Option<bool>,
}

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "pull_request"
            | "link_pull_request"
            | "reply_pull_request"
            | "resolve_pull_request_thread"
            | "comment_pull_request"
            | "create_pull_request"
    )
}

/// The bus method each tool is authorized as.
pub(super) fn method(name: &str) -> Option<&'static str> {
    Some(match name {
        "pull_request" => "pr.threads",
        "link_pull_request" => "sessions.linkPullRequest",
        "reply_pull_request" => "pr.reply",
        "resolve_pull_request_thread" => "pr.resolve",
        "comment_pull_request" => "pr.comment",
        "create_pull_request" => "pr.create",
        _ => return None,
    })
}

/// `create_pull_request` pushes and asks the provider: more than a plain
/// call's 30 seconds.
const CREATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

/// The session's working directory, from its snapshot.
async fn session_cwd(client: &Client, session: &str) -> Result<String> {
    let snapshot = client
        .call(methods::SESSIONS_SNAPSHOT, json!({"sessionId": session}))
        .await?;
    snapshot["cwd"]
        .as_str()
        .or_else(|| snapshot["snapshot"]["cwd"].as_str())
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("the session has no working directory; pass cwd"))
}

/// `pr.create`'s parameters for `create_pull_request`: the caller's own
/// session's directory unless `cwd` names one, linked as the agent's.
pub(super) fn create_params(params: &Value, session: &str, cwd: &str) -> Result<Value> {
    let mut call = json!({
        "cwd": cwd,
        "title": text(params, "title")?,
        "body": params["body"].as_str().unwrap_or_default(),
        "sessionId": session,
        "source": "agent",
    });
    if let Some(base) = params["base"]
        .as_str()
        .map(str::trim)
        .filter(|b| !b.is_empty())
    {
        call["base"] = json!(base);
    }
    if params["draft"] == true {
        call["draft"] = json!(true);
    }
    Ok(call)
}

fn text<'a>(params: &'a Value, key: &str) -> Result<&'a str> {
    params[key]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| anyhow!("{key} is required"))
}

async fn linked(client: &Client, session: &str) -> Result<Option<Value>> {
    let reply = client
        .call(
            methods::SESSIONS_PULL_REQUEST,
            json!({"sessionId": session}),
        )
        .await?;
    Ok(Some(reply["pullRequest"].clone()).filter(|link| link["url"].is_string()))
}

async fn url(client: &Client, session: &str) -> Result<String> {
    linked(client, session)
        .await?
        .and_then(|link| link["url"].as_str().map(str::to_owned))
        .ok_or_else(|| {
            anyhow!(
                "no pull request is linked to this session; open one with create_pull_request, or link an existing one with link_pull_request"
            )
        })
}

pub(super) async fn call(
    client: &Client,
    name: &str,
    params: Value,
    caller: &str,
) -> Result<Value> {
    let target: Target = crate::runtime::params::parse(params.clone())?;
    let session = target
        .session_id
        .as_ref()
        .map(|id| id.as_str().trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(caller)
        .to_owned();
    if session.is_empty() {
        bail!("sessionId is required when the caller is not a session");
    }
    match name {
        "pull_request" => {
            let Some(link) = linked(client, &session).await? else {
                let snapshot = client
                    .call(methods::SESSIONS_SNAPSHOT, json!({"sessionId": session}))
                    .await?;
                let cwd = snapshot["cwd"]
                    .as_str()
                    .or_else(|| snapshot["snapshot"]["cwd"].as_str())
                    .unwrap_or_default();
                let suggestion = if cwd.is_empty() {
                    Value::Null
                } else {
                    client
                        .call(methods::PR_FOR_BRANCH, json!({"cwd": cwd}))
                        .await
                        .unwrap_or_else(|error| json!({"error": error.to_string()}))
                };
                return Ok(json!({
                    "linked": false,
                    "suggestion": suggestion["pullRequest"],
                    "branch": suggestion["detected"]["branch"],
                    "problem": suggestion["detected"]["problem"].as_str().or(suggestion["error"].as_str()),
                    "next": "link the pull request for this work with link_pull_request",
                }));
            };
            let url = link["url"].as_str().unwrap_or_default();
            let mut threads = client
                .call(methods::PR_THREADS, json!({"url": url}))
                .await?;
            if target.include_resolved != Some(true)
                && let Some(list) = threads["threads"].as_array_mut()
            {
                list.retain(|t| t["resolved"] != true);
            }
            Ok(json!({
                "linked": true,
                "pullRequest": link,
                "unresolved": threads["unresolved"],
                "truncated": threads["truncated"],
                "threads": threads["threads"],
            }))
        }
        "link_pull_request" => {
            client
                .call(
                    "sessions.linkPullRequest",
                    json!({"sessionId": session, "url": text(&params, "url")?, "source": "agent"}),
                )
                .await
        }
        "reply_pull_request" => {
            let url = url(client, &session).await?;
            client
                .call(
                    "pr.reply",
                    json!({"url": url, "threadId": text(&params, "threadId")?, "body": text(&params, "body")?}),
                )
                .await
        }
        "resolve_pull_request_thread" => {
            let url = url(client, &session).await?;
            client
                .call(
                    "pr.resolve",
                    json!({
                        "url": url,
                        "threadId": text(&params, "threadId")?,
                        "resolved": params["resolved"].as_bool().unwrap_or(true),
                    }),
                )
                .await
        }
        "comment_pull_request" => {
            let url = url(client, &session).await?;
            client
                .call(
                    "pr.comment",
                    json!({"url": url, "body": text(&params, "body")?}),
                )
                .await
        }
        "create_pull_request" => {
            let cwd = match params["cwd"]
                .as_str()
                .map(str::trim)
                .filter(|c| !c.is_empty())
            {
                Some(cwd) => cwd.to_owned(),
                None => session_cwd(client, &session).await?,
            };
            client
                .call_with_timeout(
                    methods::PR_CREATE,
                    create_params(&params, &session, &cwd)?,
                    CREATE_TIMEOUT,
                )
                .await
        }
        _ => bail!("unknown pull request tool {name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_pull_request_runs_as_the_agent_in_its_session() {
        assert_eq!(method("create_pull_request"), Some("pr.create"));
        assert!(handles("create_pull_request"));
        let call = create_params(
            &json!({"title": " Add login ", "body": "Why", "base": "develop", "draft": true}),
            "s1",
            "/repo",
        )
        .unwrap();
        assert_eq!(
            call,
            json!({"cwd": "/repo", "title": "Add login", "body": "Why", "sessionId": "s1",
                "source": "agent", "base": "develop", "draft": true})
        );
        let plain = create_params(&json!({"title": "T"}), "s1", "/repo").unwrap();
        assert!(plain.get("base").is_none() && plain.get("draft").is_none());
        assert_eq!(plain["body"], "");
        assert!(create_params(&json!({"body": "no title"}), "s1", "/repo").is_err());
    }
}
