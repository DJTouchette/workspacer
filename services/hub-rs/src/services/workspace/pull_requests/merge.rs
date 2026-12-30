//! Finishing a pull request for the user: `pr.merge` merges it now, leaves the
//! merge to the provider until the branch's rules are met, or takes that
//! back; `pr.markReady` ends a draft.
//!
//! The rules are the ones of a review (see `once`): the server owner's own
//! connection or their paired device only, for the commit the user had in front of them, and sent
//! once. A merge the provider would only make by letting an administrator
//! past the branch's rules is not made at all.
use super::{
    MergeOrder, Service,
    model::{MergeMethod, MergeOptions, MergeState},
    once,
    remote::{Kind, PrRef},
};
use crate::runtime::Caller;
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

const BUSY: &str = "this pull request is already being merged or changed";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Action {
    /// Merge it now.
    Now,
    /// Have the provider merge it once the branch's rules are met.
    WhenReady,
    /// Take that back.
    Cancel,
}

/// How often, and how long apart, a provider that is still working out whether
/// it can be merged is asked again. Asking is what makes GitHub start.
const ASK_AGAIN: usize = 2;
const ASK_AGAIN_AFTER: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 10 } else { 1_500 });

/// `{ url, provider?, action, method?, overChecks?, commit, target?,
/// requestId }`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Merge {
    url: String,
    #[serde(default)]
    provider: Option<String>,
    action: Action,
    #[serde(default)]
    method: Option<MergeMethod>,
    /// The user was shown that checks failed or still run, and merges.
    #[serde(default)]
    over_checks: bool,
    /// The head commit the user had in front of them.
    commit: String,
    /// The branch the user was told it goes into; to merge, now or later.
    #[serde(default)]
    target: Option<String>,
    request_id: String,
}

/// `{ url, provider?, commit, requestId }`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MarkReady {
    url: String,
    #[serde(default)]
    provider: Option<String>,
    commit: String,
    request_id: String,
}

pub(super) async fn merge(service: Arc<Service>, caller: Caller, params: Merge) -> Result<Value> {
    once::in_person(&caller, "pr.merge")?;
    let pr = service.parse(
        params.url.trim(),
        super::provider_hint(params.provider.as_deref())?,
    )?;
    let commit = once::commit(&params.commit)?;
    let (sends, url) = (service.merges.clone(), pr.url());
    let id = params.request_id.clone();
    sends
        .run(&id, &url, BUSY, async move {
            match params.action {
                Action::Now => now(&service, &pr, &commit, &params).await,
                Action::WhenReady => schedule(&service, &pr, &commit, &params).await,
                Action::Cancel => cancel(&service, &pr).await,
            }
        })
        .await
}

pub(super) async fn mark_ready(
    service: Arc<Service>,
    caller: Caller,
    params: MarkReady,
) -> Result<Value> {
    once::in_person(&caller, "pr.markReady")?;
    let pr = service.parse(
        params.url.trim(),
        super::provider_hint(params.provider.as_deref())?,
    )?;
    let commit = once::commit(&params.commit)?;
    let (sends, url) = (service.merges.clone(), pr.url());
    sends
        .run(&params.request_id, &url, BUSY, async move {
            let options = options(&service, &pr).await?;
            if let Some(answer) = settled(&options, &commit) {
                return Ok(answer);
            }
            if options.state != MergeState::Draft {
                return Ok(json!({"status": "ready"}));
            }
            if !options.can_mark_ready {
                bail!("you may not change this pull request");
            }
            use super::GitProvider;
            let sent = with_provider!(service, pr.repo.kind, |p| p.mark_ready(&pr, &options).await);
            finish(&service, &pr, &commit, sent, "ready", |after| {
                after.state != MergeState::Draft
            })
            .await
        })
        .await
}

async fn options(service: &Service, pr: &PrRef) -> Result<MergeOptions> {
    match service.merge_options(pr).await? {
        Some(options) => Ok(options),
        None => bail!("merging on {} is not supported here", pr.repo.kind.label()),
    }
}

/// The answer when there is nothing left to do, or the head is no longer
/// the commit the user saw.
fn settled(options: &MergeOptions, commit: &str) -> Option<Value> {
    if options.merged {
        return Some(json!({"status": "merged"}));
    }
    if options.state == MergeState::Ended {
        return Some(json!({"status": "blocked", "message": "It was closed without merging."}));
    }
    (!options.head.eq_ignore_ascii_case(commit))
        .then(|| json!({"status": "moved", "head": options.head}))
}

fn blocked(message: &str) -> Value {
    json!({"status": "blocked", "message": message})
}

/// Its target can change without a push, as when the branch it was stacked on
/// is merged: then it is not what the user agreed to.
fn retargeted(options: &MergeOptions, asked: &Merge) -> Result<Option<Value>> {
    let Some(target) = asked.target.as_deref().filter(|t| !t.is_empty()) else {
        bail!("target is required");
    };
    Ok((target != options.target).then(|| {
        blocked(&format!(
            "It goes into {} now, not into {target}.",
            options.target
        ))
    }))
}

/// The method to merge with: the one asked for when it is allowed.
fn method(options: &MergeOptions, asked: Option<MergeMethod>) -> Result<MergeMethod> {
    let Some(usual) = options.methods.first() else {
        bail!("you may not merge this pull request");
    };
    match asked {
        None => Ok(*usual),
        Some(asked) if options.methods.contains(&asked) => Ok(asked),
        Some(_) => bail!("the repository or the target branch does not allow that way of merging"),
    }
}

async fn now(service: &Service, pr: &PrRef, commit: &str, asked: &Merge) -> Result<Value> {
    let options = options(service, pr).await?;
    if let Some(answer) = settled(&options, commit).or(retargeted(&options, asked)?) {
        return Ok(answer);
    }
    let method = method(&options, asked.method)?;
    // GitHub lets an administrator's merge past the branch's rules without
    // a word, so what it says of them is held to here.
    let refusal = match options.state {
        _ if options.queue => "The target branch merges through a queue.",
        MergeState::Ready | MergeState::Ended => "",
        MergeState::Checks if asked.over_checks => "",
        MergeState::Checks => "Not every check has passed.",
        MergeState::Blocked => {
            "A rule of the target branch is not met yet: a required check or review."
        }
        MergeState::Behind => "Its branch has to be brought up to date with the target first.",
        MergeState::Conflicts => "It conflicts with the target branch.",
        MergeState::Draft => "It is still a draft.",
        MergeState::Unknown => "The provider is still working out whether it can be merged.",
    };
    if !refusal.is_empty() {
        return Ok(blocked(refusal));
    }
    let order = MergeOrder {
        commit,
        method,
        later: false,
    };
    use super::GitProvider;
    let sent = with_provider!(service, pr.repo.kind, |p| p
        .merge(pr, &options, &order)
        .await);
    finish(service, pr, commit, sent, "merged", |after| after.merged).await
}

async fn schedule(service: &Service, pr: &PrRef, commit: &str, asked: &Merge) -> Result<Value> {
    let options = options(service, pr).await?;
    if let Some(answer) = settled(&options, commit).or(retargeted(&options, asked)?) {
        return Ok(answer);
    }
    let method = method(&options, asked.method)?;
    if options.scheduled.is_some() {
        return Ok(json!({"status": "scheduled"}));
    }
    if !options.can_schedule {
        return Ok(blocked("It cannot be left to merge by itself right now."));
    }
    let order = MergeOrder {
        commit,
        method,
        later: true,
    };
    use super::GitProvider;
    let sent = with_provider!(service, pr.repo.kind, |p| p
        .merge(pr, &options, &order)
        .await);
    finish(service, pr, commit, sent, "scheduled", |after| {
        after.scheduled.is_some()
    })
    .await
}

/// Whatever is at the head now: taking a merge back is safe for any commit.
async fn cancel(service: &Service, pr: &PrRef) -> Result<Value> {
    let options = options(service, pr).await?;
    if options.merged {
        return Ok(json!({"status": "merged"}));
    }
    if options.scheduled.is_none() {
        return Ok(json!({"status": "cancelled"}));
    }
    use super::GitProvider;
    let sent = with_provider!(service, pr.repo.kind, |p| p
        .cancel_merge(pr, &options)
        .await);
    let after = |after: &MergeOptions| after.scheduled.is_none();
    finish(service, pr, &options.head, sent, "cancelled", after).await
}

/// What became of a request that was `sent`. Only a read decides what an
/// answer left open; nothing is sent again.
async fn finish(
    service: &Service,
    pr: &PrRef,
    commit: &str,
    sent: Result<()>,
    done: &str,
    is_done: impl Fn(&MergeOptions) -> bool,
) -> Result<Value> {
    let Err(error) = sent else {
        return Ok(json!({"status": done}));
    };
    let after = service.merge_options(pr).await.ok().flatten();
    if let Some(after) = &after {
        if after.merged {
            return Ok(json!({"status": "merged"}));
        }
        let settled = is_done(after) && after.state != MergeState::Ended;
        if settled && !super::http::is_doubtful(&error) {
            return Ok(json!({"status": done}));
        }
    }
    if super::http::uncertain(&error) {
        return Ok(once::uncertain(&error.to_string()));
    }
    match after {
        // Pushed to in this very moment: that is why it was refused.
        Some(after) if !after.head.eq_ignore_ascii_case(commit) => {
            Ok(json!({"status": "moved", "head": after.head}))
        }
        _ => Err(error),
    }
}

impl Service {
    /// How the signed-in user can finish `pr`; `None` where this hub cannot.
    pub(super) async fn merge_options(&self, pr: &PrRef) -> Result<Option<MergeOptions>> {
        use super::GitProvider;
        let mut asked = 0;
        loop {
            let options = with_provider!(self, pr.repo.kind, |p| p.merge_options(pr).await)?;
            let working = matches!(&options, Some(o) if o.state == MergeState::Unknown);
            if !working || asked == ASK_AGAIN {
                return Ok(options);
            }
            asked += 1;
            tokio::time::sleep(ASK_AGAIN_AFTER).await;
        }
    }
}

#[cfg(test)]
#[path = "merge_tests.rs"]
mod tests;
