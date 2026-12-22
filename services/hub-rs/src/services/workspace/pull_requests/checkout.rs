//! Where a pull request's head is fetched from for a review, and the link of
//! the session that reviews it (`launch::review::ReviewSource`).
use super::{
    GitProvider, HeadRef, Service,
    links::{Link, Source},
    remote::{Kind, PrRef, Repo, encode},
};
use crate::services::{
    launch::review::{Review, ReviewSource},
    workspace::worktrees::PullRequestHead,
};
use anyhow::{Result, anyhow, bail};
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

/// `{ url, provider? }`, exactly.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    url: String,
    #[serde(default)]
    provider: Option<String>,
}

fn same(a: &Repo, b: &Repo) -> bool {
    a.kind == b.kind && a.host == b.host && a.display().eq_ignore_ascii_case(&b.display())
}

/// `fork`'s address, reached the way `remote` (a URL of the repository it was
/// forked from) is: over ssh or https.
fn fork_url(fork: &Repo, remote: &str) -> Result<String> {
    let project = fork.project.as_deref().unwrap_or_default();
    match fork.kind {
        Kind::AzureDevops if remote.contains("://") && !remote.starts_with("ssh://") => {
            Ok(format!(
                "https://{}/{}/{}/_git/{}",
                fork.host,
                encode(&fork.owner),
                encode(project),
                encode(&fork.name)
            ))
        }
        Kind::AzureDevops => Ok(format!(
            "git@ssh.dev.azure.com:v3/{}/{}/{}",
            encode(&fork.owner),
            encode(project),
            encode(&fork.name)
        )),
        Kind::Github => bail!("a GitHub fork is fetched from the repository it was forked from"),
    }
}

/// The address and full ref name of `pr`'s head.
pub(super) fn head_of(pr: &PrRef, from: &HeadRef, remote: &str) -> Result<PullRequestHead> {
    Ok(match from {
        HeadRef::Pull => PullRequestHead {
            url: remote.to_owned(),
            reference: format!("refs/pull/{}/head", pr.number),
        },
        HeadRef::Branch { repo, branch } => PullRequestHead {
            url: if same(repo, &pr.repo) {
                remote.to_owned()
            } else {
                fork_url(repo, remote)?
            },
            reference: format!("refs/heads/{branch}"),
        },
    })
}

impl Service {
    async fn find_review(&self, project: &Path, selection: &Value) -> Result<Review> {
        let selection = Selection::deserialize(selection)
            .map_err(|error| anyhow!("reviewPullRequest must be {{ url, provider? }}: {error}"))?;
        let detected = self.detect(project).await?;
        let hint =
            super::provider_hint(selection.provider.as_deref())?.or(detected.settings.provider);
        let pr = self.parse(selection.url.trim(), hint)?;
        // A GitHub Enterprise remote is only recognised with the hint.
        let remote = detected.remotes.iter().find_map(|(_, url, repo)| {
            let repo = repo
                .clone()
                .or_else(|| super::remote::parse_remote(url, hint))?;
            same(&repo, &pr.repo).then_some(url)
        });
        let Some(remote) = remote else {
            bail!(
                "{} has no remote for {}; choose the project that is a clone of it",
                project.display(),
                pr.repo.display()
            );
        };
        let head = with_provider!(self, pr.repo.kind, |provider| provider.head(&pr).await)?;
        Ok(Review {
            url: pr.url(),
            number: pr.number,
            head: head_of(&pr, &head.from, remote)?,
            details: json!(head.details),
        })
    }
}

impl ReviewSource for Service {
    fn find<'a>(
        &'a self,
        project: &'a Path,
        selection: &'a Value,
    ) -> BoxFuture<'a, Result<Review>> {
        Box::pin(self.find_review(project, selection))
    }

    fn link(&self, session: &str, review: &Review, commit: &str, by_agent: bool) -> Result<()> {
        let source = if by_agent {
            Source::Agent
        } else {
            Source::User
        };
        let details = serde_json::from_value(review.details.clone())?;
        self.links.set(
            session,
            Link::review(review.url.clone(), source, details, commit),
        )
    }

    fn unlink(&self, session: &str) -> Result<()> {
        self.links.forget(session)
    }
}
