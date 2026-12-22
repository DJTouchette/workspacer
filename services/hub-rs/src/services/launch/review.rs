//! What a launch needs to know to review somebody else's pull request
//! (`launch.spawn`'s `reviewPullRequest`), behind a port: the pull request
//! service finds the commit and keeps the link.
use crate::services::workspace::worktrees::PullRequestHead;
use anyhow::Result;
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;

/// `reviewPullRequest`: `{ url, provider? }`, exactly.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub url: String,
    #[serde(default)]
    pub provider: Option<String>,
}

pub struct Review {
    pub url: String,
    pub number: u64,
    pub head: PullRequestHead,
    /// The pull request as it was read, for its link.
    pub details: Value,
}

pub trait ReviewSource: Send + Sync {
    /// The pull request `selection` names, which must
    /// be one of a repository `project` has a remote for.
    fn find<'a>(
        &'a self,
        project: &'a Path,
        selection: &'a Selection,
    ) -> BoxFuture<'a, Result<Review>>;
    /// Record that `session` reviews `commit` of it.
    fn link(&self, session: &str, review: &Review, commit: &str, by_agent: bool) -> Result<()>;
    fn unlink(&self, session: &str) -> Result<()>;
}
