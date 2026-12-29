//! `pr.inbox`: the open pull requests waiting for the user's review and the
//! user's own, in the repositories of their projects.
//!
//! Each sign-in (a GitHub host, an Azure DevOps organisation) is one
//! *source*, read on its own: one that fails or is signed out says so in
//! `sources` and the others still list. Nothing here polls.
use super::{
    GitProvider, Listed, Service,
    model::PullRequest,
    remote::{Kind, Repo},
};
use crate::runtime::params::lenient;
use anyhow::{Result, anyhow, bail};
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

/// Folders looked at in one call.
const MAX_FOLDERS: usize = 300;
/// A source slower than this is reported as failed; it must stay under the
/// caller's own patience, or it would take the other sources with it.
const SOURCE_TIMEOUT: Duration = Duration::from_secs(20);

/// `{ projects? }`: folders to look in besides config.yaml's projects.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct Inbox {
    #[serde(deserialize_with = "lenient")]
    projects: Option<Vec<String>>,
}

struct Source {
    kind: Kind,
    host: String,
    /// The Azure DevOps organisation.
    owner: Option<String>,
    /// Each repository with the project folders it is checked out in.
    repos: Vec<(Repo, Vec<String>)>,
}

impl Source {
    fn wire(&self) -> Value {
        json!({
            "provider": self.kind,
            "host": self.host,
            "name": match &self.owner {
                Some(owner) => format!("{} ({owner})", self.kind.label()),
                None if self.host == "github.com" => self.kind.label().to_owned(),
                None => format!("{} ({})", self.kind.label(), self.host),
            },
            "repos": self.repos.len(),
        })
    }

    fn row(&self, pr: &PullRequest) -> Value {
        let projects = self
            .repos
            .iter()
            .find(|(repo, _)| repo.display() == pr.repo)
            .map(|(_, folders)| folders.as_slice())
            .unwrap_or_default();
        let mut row = json!(pr);
        row["projects"] = json!(projects);
        row
    }
}

pub(super) async fn inbox(service: &Service, params: Inbox) -> Result<Value> {
    let config = service.config.as_ref().map(|c| c.get()).unwrap_or_default();
    let mut named: Vec<String> = config["projects"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(folder, _)| folder.clone())
        .collect();
    for folder in params.projects.unwrap_or_default() {
        named.push(folder);
    }
    let mut folders: Vec<String> = Vec::new();
    for folder in named {
        if Path::new(&folder).is_absolute() && !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    if folders.len() > MAX_FOLDERS {
        bail!("too many projects (max {MAX_FOLDERS})");
    }
    let looked_at = folders.len();
    // A folder that is gone or is no repository has no pull requests.
    let found: Vec<(String, Vec<Repo>)> = stream::iter(folders)
        .map(|folder| async move {
            let repos = repositories(service, Path::new(&folder)).await;
            (folder, repos)
        })
        .buffered(8)
        .collect()
        .await;
    let mut sources: Vec<Source> = Vec::new();
    for (folder, repos) in found {
        for repo in repos {
            add(&mut sources, &folder, repo);
        }
    }
    // Collected first: a borrowing closure inside the stream is not general
    // enough for the handler's `Send` future.
    let reads: Vec<_> = sources.iter().map(|source| list(service, source)).collect();
    let lists: Vec<Result<Listed>> = stream::iter(reads).buffered(8).collect().await;
    let (mut review, mut mine, mut wired) = (Vec::new(), Vec::new(), Vec::new());
    for (source, list) in sources.iter().zip(lists) {
        let mut wire = source.wire();
        match list {
            Ok(list) => {
                review.extend(list.review.iter().map(|pr| source.row(pr)));
                mine.extend(list.mine.iter().map(|pr| source.row(pr)));
                wire["truncated"] = json!(list.truncated);
                wire["problem"] = json!(list.problem);
            }
            Err(error) => wire["error"] = json!(error.to_string()),
        }
        wired.push(wire);
    }
    Ok(json!({
        "review": review,
        "mine": mine,
        "sources": wired,
        "projects": looked_at,
    }))
}

/// The user's own open pull requests in the repository `cwd` is in, its
/// remotes' included, and whether that is all of them.
pub(crate) async fn mine(service: &Service, cwd: &Path) -> Result<(Vec<PullRequest>, bool)> {
    let mut sources = Vec::new();
    for repo in repositories(service, cwd).await {
        add(&mut sources, &cwd.to_string_lossy(), repo);
    }
    if sources.is_empty() {
        bail!("its folder has no repository with pull requests");
    }
    let (mut mine, mut all) = (Vec::new(), true);
    for source in &sources {
        let list = list(service, source).await?;
        all &= !list.truncated && list.problem.is_none();
        mine.extend(list.mine);
    }
    Ok((mine, all))
}

async fn list(service: &Service, source: &Source) -> Result<Listed> {
    let repos: Vec<Repo> = source.repos.iter().map(|(repo, _)| repo.clone()).collect();
    let list = async {
        with_provider!(service, source.kind, |provider| provider
            .inbox(&repos)
            .await)
    };
    tokio::time::timeout(SOURCE_TIMEOUT, list)
        .await
        .unwrap_or_else(|_| Err(anyhow!("{} took too long to answer", source.kind.label())))
}

/// Every repository `folder` has a remote for: with a fork's checkout the
/// pull requests are in `upstream`, not in `origin`.
async fn repositories(service: &Service, folder: &Path) -> Vec<Repo> {
    if !folder.is_dir() {
        return Vec::new();
    }
    let Ok(detected) = service.detect(folder).await else {
        return Vec::new();
    };
    let wanted = detected.settings.provider;
    detected
        .remotes
        .into_iter()
        .filter_map(|(_, _, repo)| repo)
        .filter(|repo| wanted.is_none_or(|kind| kind == repo.kind))
        .collect()
}

fn add(sources: &mut Vec<Source>, folder: &str, repo: Repo) {
    let owner = (repo.kind == Kind::AzureDevops).then(|| repo.owner.to_lowercase());
    let at = sources
        .iter()
        .position(|s| s.kind == repo.kind && s.host == repo.host && s.owner == owner)
        .unwrap_or_else(|| {
            sources.push(Source {
                kind: repo.kind,
                host: repo.host.clone(),
                owner,
                repos: Vec::new(),
            });
            sources.len() - 1
        });
    let repos = &mut sources[at].repos;
    match repos
        .iter_mut()
        .find(|(known, _)| known.display().eq_ignore_ascii_case(&repo.display()))
    {
        Some((_, folders)) => {
            if !folders.iter().any(|known| known == folder) {
                folders.push(folder.to_owned());
            }
        }
        None => repos.push((repo, vec![folder.to_owned()])),
    }
}
