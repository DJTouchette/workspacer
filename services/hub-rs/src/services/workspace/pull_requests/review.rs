//! Submitting the user's review of a pull request (`pr.submitReview`).
//!
//! A review speaks for the user and can let a change through, so only the
//! server owner's own connection may submit one: not a session's token, a
//! plugin or a paired device. It is sent once. When the answer is lost the
//! result says `uncertain` instead of trying again, and a request id seen
//! before gets its first result back (see `once`).
use super::{NewReview, Sent, Service, once, remote::Kind, remote::PrRef};
use crate::runtime::Caller;
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

/// GitHub's limit for a review's text.
const BODY_MAX: usize = 65_536;

pub(crate) use super::ReviewVerdict as Verdict;

/// `{ url, provider?, verdict, body, commit, requestId }`.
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
    request_id: String,
}

pub(super) async fn submit(service: Arc<Service>, caller: Caller, params: Submit) -> Result<Value> {
    once::owner(&caller, "pr.submitReview")?;
    let pr = service.parse(
        params.url.trim(),
        super::provider_hint(params.provider.as_deref())?,
    )?;
    let body = params.body.trim().to_owned();
    if body.chars().count() > BODY_MAX {
        bail!("the review is too long (max {BODY_MAX} characters)");
    }
    if body.is_empty() && params.verdict != Verdict::Approve {
        bail!("write what you want to say first");
    }
    let commit = once::commit(&params.commit)?;
    let (sends, url) = (service.submissions.clone(), pr.url());
    let busy = "a review of this pull request is already being submitted";
    sends
        .run(&params.request_id, &url, busy, async move {
            send(&service, &pr, &commit, params.verdict, &body).await
        })
        .await
}

async fn send(
    service: &Service,
    pr: &PrRef,
    commit: &str,
    verdict: Verdict,
    body: &str,
) -> Result<Value> {
    use super::GitProvider;
    with_provider!(service, pr.repo.kind, |provider| {
        let target = provider.review_target(pr).await?;
        if !target.head.eq_ignore_ascii_case(commit) {
            return Ok(json!({"status": "moved", "head": target.head}));
        }
        let review = NewReview { verdict, body };
        let mut result = match provider.submit_review(pr, &target, &review).await {
            Ok(Sent::Whole) => json!({"status": "submitted"}),
            Ok(Sent::CommentOnly(message)) => {
                json!({"status": "comment-only", "message": message})
            }
            Err(error) if super::http::uncertain(&error) => {
                return Ok(once::uncertain(&error.to_string()));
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

pub(crate) fn object_name(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
#[path = "review_tests.rs"]
pub(crate) mod tests;
