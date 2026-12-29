//! Submitting the user's review of a pull request (`pr.submitReview`).
//!
//! A review speaks for the user and can let a change through, so only the
//! server owner's own connection may submit one: not a session's token, a
//! plugin or a paired device. It is sent once. When the answer is lost the
//! result says `uncertain` instead of trying again, and a request id seen
//! before gets its first result back.
use super::{LineComment, NewReview, Sent, Service, line_comments, remote::Kind, remote::PrRef};
use crate::runtime::Caller;
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::Arc};

/// Results kept for repeated request ids.
const REMEMBERED: usize = 100;
/// GitHub's limit for a review's text.
const BODY_MAX: usize = 65_536;

pub(crate) use super::ReviewVerdict as Verdict;

/// `{ url, provider?, verdict, body, commit, comments?, requestId }`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Submit {
    url: String,
    #[serde(default)]
    provider: Option<String>,
    verdict: Verdict,
    #[serde(default)]
    body: String,
    /// The head commit the user had in front of them.
    commit: String,
    /// On lines of `pr.diff`.
    #[serde(default)]
    comments: Vec<LineComment>,
    request_id: String,
}

/// Reviews being sent, and what came of the last ones.
#[derive(Default)]
pub(crate) struct Submissions(std::sync::Mutex<State>);

#[derive(Default)]
struct State {
    /// URLs of the pull requests a review is being sent to.
    sending: Vec<String>,
    done: VecDeque<(String, Value)>,
}

/// Whether `caller` is the person who owns this server, at their own
/// connection. The method is in the owner-only contract too; this holds even
/// where that list is not consulted.
fn owner(caller: &Caller) -> Result<()> {
    if !caller.authenticated_host
        || !caller.trusted
        || caller.scope != "operator"
        || caller.federated
        || !caller.plugin_id.is_empty()
    {
        bail!("pr.submitReview requires the server owner");
    }
    Ok(())
}

pub(super) async fn submit(service: Arc<Service>, caller: Caller, params: Submit) -> Result<Value> {
    owner(&caller)?;
    let pr = service.parse(
        params.url.trim(),
        super::provider_hint(params.provider.as_deref())?,
    )?;
    let body = params.body.trim().to_owned();
    if body.chars().count() > BODY_MAX {
        bail!("the review is too long (max {BODY_MAX} characters)");
    }
    let mut comments = params.comments;
    line_comments::check(&mut comments)?;
    let said = !body.is_empty() || (params.verdict == Verdict::Comment && !comments.is_empty());
    if !said && params.verdict != Verdict::Approve {
        bail!("write what you want to say first");
    }
    let commit = params.commit.trim().to_ascii_lowercase();
    if !object_name(&commit) {
        bail!("commit must be a full commit id");
    }
    let id = params.request_id.trim().to_owned();
    if id.is_empty() || id.len() > 100 {
        bail!("requestId is required");
    }
    let url = pr.url().to_lowercase();
    {
        let mut state = service.submissions.0.lock().unwrap();
        if let Some((_, result)) = state.done.iter().find(|(known, _)| *known == id) {
            return Ok(result.clone());
        }
        if state.sending.contains(&url) {
            bail!("a review of this pull request is already being submitted");
        }
        state.sending.push(url.clone());
    }
    // On its own task: a caller that goes away does not stop a review half
    // way, nor lose the record of it.
    let task = tokio::spawn(async move {
        let _sending = Sending {
            service: service.clone(),
            url,
        };
        let result = send(&service, &pr, &commit, params.verdict, &body, &comments).await;
        if let Ok(result) = &result {
            let mut state = service.submissions.0.lock().unwrap();
            state.done.push_back((id, result.clone()));
            if state.done.len() > REMEMBERED {
                state.done.pop_front();
            }
        }
        result
    });
    match task.await {
        Ok(result) => result,
        Err(error) => Ok(uncertain(&format!("the hub stopped sending it: {error}"))),
    }
}

/// Clears the in-flight mark whatever way the task ends.
struct Sending {
    service: Arc<Service>,
    url: String,
}
impl Drop for Sending {
    fn drop(&mut self) {
        if let Ok(mut state) = self.service.submissions.0.lock() {
            state.sending.retain(|url| *url != self.url);
        }
    }
}

async fn send(
    service: &Service,
    pr: &PrRef,
    commit: &str,
    verdict: Verdict,
    body: &str,
    comments: &[LineComment],
) -> Result<Value> {
    use super::GitProvider;
    with_provider!(service, pr.repo.kind, |provider| {
        let target = provider.review_target(pr).await?;
        if !target.head.eq_ignore_ascii_case(commit) {
            return Ok(json!({"status": "moved", "head": target.head}));
        }
        let mut posted = 0;
        if !comments.is_empty() && line_comments::one_by_one(pr.repo.kind) {
            let (arrived, error) = line_comments::post(service, pr, commit, comments).await;
            match error {
                Some(error) if arrived == 0 && !super::http::uncertain(&error) => {
                    return Err(error);
                }
                Some(error) => return Ok(partial(arrived, &error)),
                None => posted = arrived,
            }
        }
        let review = NewReview {
            verdict,
            body,
            comments,
        };
        // Only line comments, and they are there.
        let sent = if posted > 0 && body.is_empty() && verdict == Verdict::Comment {
            Ok(Sent::Whole)
        } else {
            provider.submit_review(pr, &target, &review).await
        };
        let mut result = match sent {
            Ok(Sent::Whole) => json!({"status": "submitted"}),
            Ok(Sent::CommentOnly(message)) => {
                json!({"status": "comment-only", "message": message})
            }
            Err(error) if posted > 0 => return Ok(partial(posted, &error)),
            Err(error) if super::http::uncertain(&error) => {
                return Ok(uncertain(&error.to_string()));
            }
            Err(error) => return Err(error),
        };
        // Only GitHub ties a review to a commit for certain: say so when a
        // push slipped in between.
        if pr.repo.kind != Kind::Github
            && let Ok(after) = provider.review_target(pr).await
            && !after.head.eq_ignore_ascii_case(commit)
        {
            result["head"] = json!(after.head);
        }
        Ok(result)
    })
}

/// The first `posted` line comments are there, and nothing after them, unless
/// `uncertain`: then the next thing sent may be too.
fn partial(posted: usize, error: &anyhow::Error) -> Value {
    json!({"status": "partial", "posted": posted, "message": error.to_string(),
        "uncertain": super::http::uncertain(error)})
}

fn uncertain(message: &str) -> Value {
    json!({"status": "uncertain", "message": message})
}

pub(crate) fn object_name(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
#[path = "review_tests.rs"]
pub(crate) mod tests;
