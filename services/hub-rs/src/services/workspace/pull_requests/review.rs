//! Submitting the user's review of a pull request (`pr.submitReview`).
//!
//! A review speaks for the user and can let a change through, so only the
//! server owner's own connection may submit one, or their paired device with
//! Full control: not a session's token, a plugin or a job. It is sent once. When the answer is lost the
//! result says `uncertain` instead of trying again, and a request id seen
//! before gets its first result back (see `once`).
use super::{
    LineComment, NewReview, Sent, Service, line_comments, once, remote::Kind, remote::PrRef,
};
use crate::runtime::Caller;
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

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
    /// Send nothing: say what became of `request_id`, for a caller that never
    /// got its answer.
    #[serde(default)]
    check: bool,
}

/// No comment is posted on its own later than this into a review. What may
/// follow it (that request, the text, the verdict and a last look at the head)
/// then still fits in the call's 180 s, so its answer reaches the user.
const POST_WITHIN: Duration = Duration::from_secs(80);

pub(super) async fn submit(service: Arc<Service>, caller: Caller, params: Submit) -> Result<Value> {
    once::in_person(&caller, "pr.submitReview")?;
    let pr = service.parse(
        params.url.trim(),
        super::provider_hint(params.provider.as_deref())?,
    )?;
    if params.check {
        return service.submissions.outcome(&params.request_id, &pr.url());
    }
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
    let commit = once::commit(&params.commit)?;
    let (sends, url) = (service.submissions.clone(), pr.url());
    let busy = "a review of this pull request is already being submitted";
    sends
        .run(&params.request_id, &url, busy, async move {
            send(&service, &pr, &commit, params.verdict, &body, &comments).await
        })
        .await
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
    let until = Instant::now() + POST_WITHIN;
    with_provider!(service, pr.repo.kind, |provider| {
        let target = provider.review_target(pr).await?;
        if !target.head.eq_ignore_ascii_case(commit) {
            return Ok(json!({"status": "moved", "head": target.head}));
        }
        let mut posted = 0;
        if !comments.is_empty() && line_comments::one_by_one(pr.repo.kind) {
            let (arrived, error) = line_comments::post(service, pr, commit, comments, until).await;
            match error {
                Some(error) if arrived == 0 && !super::http::uncertain(&error) => {
                    return Err(error);
                }
                Some(error) => return Ok(partial(arrived, comments.len(), &error)),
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
            Err(error) if posted > 0 => return Ok(partial(posted, comments.len(), &error)),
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

/// The first `posted` of `total` line comments are there, and nothing after
/// them, unless `uncertain`: then the next thing sent may be too.
fn partial(posted: usize, total: usize, error: &anyhow::Error) -> Value {
    json!({"status": "partial", "posted": posted, "total": total, "message": error.to_string(),
        "uncertain": super::http::uncertain(error)})
}

pub(crate) fn object_name(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
#[path = "review_tests.rs"]
pub(crate) mod tests;
