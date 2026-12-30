//! Pull requests on GitHub, Azure DevOps, GitLab and Gitea, behind one `GitProvider` trait.
//!
//! The provider for a working directory comes from its project's `git`
//! settings in config.yaml (`projects.<path>.git.provider`: `github`,
//! `azure-devops`, `gitlab`, `gitea`, or absent for automatic; a worktree
//! with none of its own has its main checkout's) and otherwise from the git
//! remote's host. Credentials come from the provider CLIs, and
//! for GitLab and Gitea from `gitServers` (see `credentials`). Bus methods:
//!
//! - `pr.providers` — each provider's CLI and sign-in state
//! - `pr.detect {cwd}` — the project's provider, remotes, repository, branch
//! - `pr.forBranch {cwd}` — the open pull request for the current branch
//! - `pr.search {cwd, query?, limit?}` — pull requests by number or title,
//!   for the composer's `#` menu
//! - `pr.get {url}` — details: description, reviews, CI and mergeability,
//!   each absent when it cannot be read; `pr.threads {url}` — discussion
//! - `pr.diff {url}` — the changed files with their patches (see `diff`)
//! - every method on one pull request takes `provider`, which a GitHub
//!   Enterprise URL needs
//! - `pr.reply {url, threadId, body}`, `pr.comment {url, body}`,
//!   `pr.resolve {url, threadId, resolved}`
//! - `pr.draft {cwd, base?, generate?}` — a proposed title and description
//!   for the checked-out branch; `pr.create {cwd, title, body, base?, draft?,
//!   sessionId?, source?}` — publish the branch and open its pull request
//!   (see `create`)
//! - `pr.inbox {projects?}` — open pull requests waiting for the user's
//!   review, and the user's own, across their projects (see `inbox`)
//! - `pr.submitReview {url, verdict, body, commit, requestId}` — the user's
//!   review; the server owner only, also on their paired device (see `once`)
//! - `pr.merge {url, action, method?, overChecks?, commit, requestId}` and
//!   `pr.markReady {url, commit, requestId}` — merge it, now or when the
//!   branch's rules are met, and end a draft; the same people only (see
//!   `merge`). `pr.get`'s `merge` says what is possible
//! - `pr.checkLog {url, check?, before?, lines?}` — lines of a failed check's
//!   log, masked; `pr.rerunCheck {url, check?}` — run it again (see
//!   `check_log`)
//!
//! Linking a session (`sessions.linkPullRequest`,
//! `sessions.unlinkPullRequest`) lives with the session service, which
//! republishes the session's snapshot with its `pullRequest`.
pub(crate) mod azure;
pub(crate) mod credentials;
pub(crate) mod gitea;
pub(crate) mod github;
pub(crate) mod gitlab;
pub(crate) mod http;
pub(crate) mod links;
pub(crate) mod model;
pub(crate) mod remote;

use crate::Registrar;
use crate::runtime::params::lenient;
use crate::services::{
    platform::paths::plain_path,
    workspace::{
        servers,
        worktrees::{artifact_cleanup::linked_worktree, main_checkout},
    },
};
use anyhow::{Result, anyhow, bail};
use check_log::Log;
use credentials::Credentials;
pub(crate) use line_comments::LineComment;
use model::{Comment, MergeMethod, MergeOptions, PullRequest, Reading, Threads};
use remote::{Kind, PrRef, Repo};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
};
use workspacer_kernel::{ProjectPath, methods};

/// What every hosted git service offers for pull requests.
pub(crate) trait GitProvider: Send + Sync {
    /// A pull request with everything that can be read about it.
    fn pull_request(&self, pr: &PrRef) -> impl Future<Output = Result<PullRequest>> + Send;
    /// The open pull request whose source is `branch`, if any.
    fn for_branch(
        &self,
        repo: &Repo,
        branch: &str,
    ) -> impl Future<Output = Result<Option<PullRequest>>> + Send;
    fn threads(&self, pr: &PrRef) -> impl Future<Output = Result<Threads>> + Send;
    /// Both of the above for the watch, in as few requests as possible.
    fn read(&self, pr: &PrRef) -> impl Future<Output = Result<Reading>> + Send;
    fn reply(
        &self,
        pr: &PrRef,
        thread: &str,
        body: &str,
    ) -> impl Future<Output = Result<Comment>> + Send;
    /// Pull requests of `repo` for the composer's `#` menu, most recently
    /// updated first: `text` is words of a title, `number` the start of a
    /// pull request number; neither = the most recent ones.
    fn search(
        &self,
        repo: &Repo,
        query: &PrQuery,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<PullRequest>>> + Send;
    /// A new top-level comment on the pull request, and the thread it is in.
    fn comment(
        &self,
        pr: &PrRef,
        body: &str,
    ) -> impl Future<Output = Result<(String, Comment)>> + Send;
    fn set_resolved(
        &self,
        pr: &PrRef,
        thread: &str,
        resolved: bool,
    ) -> impl Future<Output = Result<()>> + Send;
    /// The repository's default branch as the provider reports it.
    fn default_branch(&self, repo: &Repo) -> impl Future<Output = Result<Option<String>>> + Send;
    /// Open a pull request from `request.head` into `request.base`, both
    /// branches of `repo` itself. Title and body travel as data (GraphQL
    /// variables, JSON values), never inside a query or a path.
    fn create(
        &self,
        repo: &Repo,
        request: &NewPullRequest<'_>,
    ) -> impl Future<Output = Result<PullRequest>> + Send;
    /// Open pull requests waiting for the signed-in user's review, and the
    /// user's own, in `repos` (at least one, all behind one sign-in).
    fn inbox(&self, repos: &[Repo]) -> impl Future<Output = Result<Listed>> + Send;
    /// The pull request and where its head commit can be fetched from.
    fn head(&self, pr: &PrRef) -> impl Future<Output = Result<Head>> + Send;
    /// What a review is submitted against right now.
    fn review_target(&self, pr: &PrRef) -> impl Future<Output = Result<ReviewTarget>> + Send;
    /// Submit a review of `target.head` as the signed-in user. Asked once:
    /// an error `http::uncertain` accepts may still have gone through.
    fn submit_review(
        &self,
        pr: &PrRef,
        target: &ReviewTarget,
        review: &NewReview<'_>,
    ) -> impl Future<Output = Result<Sent>> + Send;
    /// How the signed-in user can finish it right now; `None` where that is
    /// not supported.
    fn merge_options(
        &self,
        _pr: &PrRef,
    ) -> impl Future<Output = Result<Option<MergeOptions>>> + Send {
        async { Ok(None) }
    }
    /// Merge `order.commit`, or leave it to the provider to. Asked once, like
    /// the two below: an error `http::uncertain` accepts may still have gone
    /// through.
    fn merge(
        &self,
        _pr: &PrRef,
        _options: &MergeOptions,
        _order: &MergeOrder<'_>,
    ) -> impl Future<Output = Result<()>> + Send {
        async { bail!("merging is not supported on this provider") }
    }
    /// Take back what was left to the provider to merge.
    fn cancel_merge(
        &self,
        _pr: &PrRef,
        _options: &MergeOptions,
    ) -> impl Future<Output = Result<()>> + Send {
        async { bail!("merging is not supported on this provider") }
    }
    /// End a draft.
    fn mark_ready(
        &self,
        _pr: &PrRef,
        _options: &MergeOptions,
    ) -> impl Future<Output = Result<()>> + Send {
        async { bail!("drafts cannot be marked ready on this provider") }
    }
    /// The last `keep` bytes of the log of the failed check `id` (a
    /// `Check::id`) of `commit`.
    fn check_log(
        &self,
        pr: &PrRef,
        _id: &str,
        _commit: &str,
        _keep: usize,
    ) -> impl Future<Output = Result<Log>> + Send {
        let label = pr.repo.kind.label();
        async move { bail!("logs of checks on {label} are not read here") }
    }
    /// Run the failed check `id` of `commit` again.
    fn rerun_check(
        &self,
        pr: &PrRef,
        _id: &str,
        _commit: &str,
    ) -> impl Future<Output = Result<()>> + Send {
        let label = pr.repo.kind.label();
        async move { bail!("checks on {label} are not run again from here") }
    }
}

/// A merge the user asked for.
pub(crate) struct MergeOrder<'a> {
    pub commit: &'a str,
    pub method: MergeMethod,
    /// Once the branch's rules are met, rather than now.
    pub later: bool,
}

/// What one sign-in lists for the inbox, most recently updated first.
#[derive(Clone, Debug, Default)]
pub(crate) struct Listed {
    pub review: Vec<PullRequest>,
    pub mine: Vec<PullRequest>,
    /// There were more than were read.
    pub truncated: bool,
    /// Why some of it is missing.
    pub problem: Option<String>,
}

pub(crate) struct Head {
    pub details: PullRequest,
    pub from: HeadRef,
}

/// Where a pull request's head can be fetched from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HeadRef {
    /// The ref its own repository keeps for it (`refs/pull/<number>/head`).
    Pull,
    /// A branch of its own repository or of a fork.
    Branch { repo: Repo, branch: String },
}

pub(crate) struct ReviewTarget {
    /// What the provider takes a review by: the pull request's node
    /// (GitHub), the reviewer (Azure DevOps, GitLab).
    pub id: String,
    pub head: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ReviewVerdict {
    Approve,
    RequestChanges,
    Comment,
}

pub(crate) struct NewReview<'a> {
    pub verdict: ReviewVerdict,
    /// May be empty for an approval, or beside line comments.
    pub body: &'a str,
    /// On lines of the diff. GitLab and Azure DevOps got theirs before.
    pub comments: &'a [LineComment],
}

/// What a submitted review left at the provider.
pub(crate) enum Sent {
    Whole,
    /// The provider took the text as a comment, but not the verdict.
    CommentOnly(String),
}

/// What `pr.create` asks a provider to open; checked before it gets here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewPullRequest<'a> {
    pub head: &'a str,
    pub base: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub draft: bool,
}

/// What the composer's `#` menu typed, as a pull request search reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PrQuery {
    Recent,
    /// The open ones, newest first.
    Newest,
    /// Digits: pull requests whose number starts with them.
    Number(u64),
    /// Words of a title, free of anything a provider's search syntax reads
    /// as a qualifier.
    Text(String),
}

impl PrQuery {
    pub(crate) fn parse(raw: &str) -> Self {
        let raw = raw.trim().trim_start_matches(['#', '!']).trim();
        if raw.is_empty() {
            return PrQuery::Recent;
        }
        if raw.len() <= 10 && raw.bytes().all(|b| b.is_ascii_digit()) {
            return match raw.parse::<u64>() {
                Ok(0) | Err(_) => PrQuery::Recent,
                Ok(n) => PrQuery::Number(n),
            };
        }
        let words: Vec<String> = raw
            .chars()
            .take(200)
            .map(|c| {
                if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    c
                } else {
                    ' '
                }
            })
            .collect::<String>()
            .split_whitespace()
            // A leading `-` excludes and AND/OR/NOT combine in GitHub's
            // search (in any case, with parentheses), which could widen it
            // past the repository: they are dropped.
            .map(|w| w.trim_start_matches('-'))
            .filter(|w| {
                !w.is_empty()
                    && !["and", "or", "not"]
                        .iter()
                        .any(|op| w.eq_ignore_ascii_case(op))
            })
            .map(str::to_owned)
            .collect();
        if words.is_empty() {
            PrQuery::Recent
        } else {
            PrQuery::Text(words.join(" "))
        }
    }

    /// Whether a pull request matches, for providers that filter a recent
    /// list themselves.
    pub(crate) fn matches(&self, pr: &PullRequest) -> bool {
        match self {
            PrQuery::Recent | PrQuery::Newest => true,
            PrQuery::Number(n) => pr.number.to_string().starts_with(&n.to_string()),
            PrQuery::Text(words) => {
                let title = pr.title.to_lowercase();
                words
                    .split_whitespace()
                    .all(|w| title.contains(&w.to_lowercase()))
            }
        }
    }
}

/// How long `pr.get` waits to hear how the pull request can be merged.
const MERGE_READ: std::time::Duration = std::time::Duration::from_secs(12);

/// Runs `$body` with `$provider` bound to the implementation for `$kind`.
macro_rules! with_provider {
    ($service:expr, $kind:expr, |$provider:ident| $body:expr) => {
        match $kind {
            Kind::Github => {
                let $provider = &$service.github;
                $body
            }
            Kind::AzureDevops => {
                let $provider = &$service.azure;
                $body
            }
            Kind::Gitlab => {
                let $provider = &$service.gitlab;
                $body
            }
            Kind::Gitea => {
                let $provider = &$service.gitea;
                $body
            }
        }
    };
}

// After `with_provider!`, which it uses.
pub(crate) mod check_log;
mod checkout;
pub(crate) mod create;
mod diff;
pub(crate) mod inbox;
mod line_comments;
mod merge;
mod once;
#[cfg(test)]
pub(crate) use once::in_person;
pub(crate) mod review;

/// A project's `git` settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProjectGit {
    /// The project's key in config.yaml, when the directory belongs to one.
    pub project: Option<ProjectPath>,
    pub provider: Option<Kind>,
    /// The remote to read (default: `origin`, else the first).
    pub remote: Option<String>,
}

impl ProjectGit {
    fn chosen(&self) -> bool {
        self.provider.is_some() || self.remote.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Detected {
    pub settings: ProjectGit,
    /// Every remote, with the repository it names when recognised.
    pub remotes: Vec<(String, String, Option<Repo>)>,
    pub repo: Option<Repo>,
    /// The remote `repo` was read from: the one `pr.create` publishes to.
    pub remote: Option<String>,
    pub branch: Option<String>,
    /// Why there is no repository, when there is none.
    pub problem: Option<String>,
}

impl Detected {
    fn wire(&self) -> Value {
        let mut candidates: Vec<Kind> = self
            .remotes
            .iter()
            .filter_map(|(_, _, repo)| repo.as_ref().map(|r| r.kind))
            .collect();
        candidates.dedup();
        json!({
            "project": self.settings.project,
            "configured": self.settings.provider,
            "remote": self.settings.remote,
            "remotes": self.remotes.iter().map(|(name, url, repo)| json!({
                "name": name, "url": url, "provider": repo.as_ref().map(|r| r.kind),
            })).collect::<Vec<_>>(),
            "candidates": candidates,
            "provider": self.repo.as_ref().map(|r| r.kind),
            "repo": self.repo.as_ref().map(Repo::display),
            "branch": self.branch,
            "problem": self.problem,
        })
    }
}

pub(crate) struct Service {
    github: github::GitHub,
    azure: azure::Azure,
    gitlab: gitlab::Gitlab,
    gitea: gitea::Gitea,
    credentials: Arc<Credentials>,
    config: Option<Arc<crate::services::shell::config::Config>>,
    home: Option<PathBuf>,
    pub(crate) links: Arc<links::Links>,
    /// Writes `pr.draft {generate: true}` descriptions (the shell's provider
    /// utilities), when this hub has a model to ask.
    pub(crate) writer: Option<Arc<dyn create::DraftWriter>>,
    /// Sessions' link for a pull request `pr.create` opened; set once the
    /// session service installs (it is built after Workspace).
    pub(crate) opened_linker: std::sync::OnceLock<create::OpenedLinker>,
    /// The tickets attached to the sessions in a folder, for `pr.draft`; set
    /// by the session service too.
    pub(crate) ticket_lookup: std::sync::OnceLock<create::TicketLookup>,
    /// Republishes a session whose linked pull request `pr.get` found
    /// changed; set by the session service too.
    refreshed: std::sync::OnceLock<Refreshed>,
    submissions: once::Once,
    /// Merges, and drafts made ready.
    merges: once::Once,
    reruns: check_log::Reruns,
}

pub(crate) type Refreshed = Arc<dyn Fn(String) + Send + Sync>;

/// `pullRequests` in config.yaml; both default on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Settings {
    /// Link a session to the open pull request for its branch.
    pub auto_link: bool,
    /// Tell an idle agent what is new on its linked pull request.
    pub notify: bool,
}

impl Service {
    pub(crate) fn new(
        config: Arc<crate::services::shell::config::Config>,
        home: Option<PathBuf>,
        links: Arc<links::Links>,
        writer: Option<Arc<dyn create::DraftWriter>>,
    ) -> Self {
        let credentials = Arc::new(Credentials::cli({
            let (config, home) = (config.clone(), home.clone());
            Box::new(move || servers::all(&config.get(), home.as_deref()))
        }));
        Self {
            github: github::GitHub::new(credentials.clone(), None),
            azure: azure::Azure::new(credentials.clone(), None),
            gitlab: gitlab::Gitlab::new(credentials.clone(), None),
            gitea: gitea::Gitea::new(credentials.clone(), None),
            credentials,
            config: Some(config),
            home,
            links,
            writer,
            opened_linker: Default::default(),
            ticket_lookup: Default::default(),
            refreshed: Default::default(),
            submissions: Default::default(),
            merges: Default::default(),
            reruns: Default::default(),
        }
    }

    /// The sign-ins, which GitHub's issues are read with too.
    pub(crate) fn credentials(&self) -> Arc<Credentials> {
        self.credentials.clone()
    }

    /// How Sessions links a session to a pull request `pr.create` opened.
    /// The first one set stays.
    pub(crate) fn set_opened_linker(&self, linker: create::OpenedLinker) {
        let _ = self.opened_linker.set(linker);
    }

    pub(crate) fn set_ticket_lookup(&self, lookup: create::TicketLookup) {
        let _ = self.ticket_lookup.set(lookup);
    }

    pub(crate) fn set_refreshed(&self, refreshed: Refreshed) {
        let _ = self.refreshed.set(refreshed);
    }

    /// Both providers against a local server, with fixed credentials.
    #[cfg(test)]
    pub(crate) fn for_tests(base: &str, links: Arc<links::Links>) -> Self {
        let credentials = Arc::new(Credentials::fixed(
            [
                (Kind::Github, credentials::Auth::Bearer("gh-token".into())),
                (
                    Kind::AzureDevops,
                    credentials::Auth::Basic("ado-token".into()),
                ),
                (Kind::Gitlab, credentials::Auth::Bearer("gl-token".into())),
                (Kind::Gitea, credentials::Auth::Bearer("gt-token".into())),
            ]
            .into(),
        ));
        Self {
            github: github::GitHub::new(credentials.clone(), Some(format!("{base}/github"))),
            azure: azure::Azure::new(credentials.clone(), Some(format!("{base}/azure"))),
            gitlab: gitlab::Gitlab::new(credentials.clone(), Some(format!("{base}/gitlab"))),
            gitea: gitea::Gitea::new(credentials.clone(), Some(format!("{base}/gitea"))),
            credentials,
            config: None,
            home: None,
            links,
            writer: None,
            opened_linker: Default::default(),
            ticket_lookup: Default::default(),
            refreshed: Default::default(),
            submissions: Default::default(),
            merges: Default::default(),
            reruns: Default::default(),
        }
    }

    pub(crate) fn settings(&self) -> Settings {
        let config = self.config.as_ref().map(|c| c.get()).unwrap_or_default();
        let section = &config["pullRequests"];
        Settings {
            auto_link: section["autoLink"] != false,
            notify: section["notifyAgent"] != false,
        }
    }

    /// Whether this hub posted the comment (from the app or an agent): never
    /// news to the agent that is watching the pull request.
    pub(crate) fn posted_by_us(&self, pr: &PrRef, thread: &str, comment: &str) -> bool {
        self.links.posted(&pr.global_comment_key(thread, comment))
    }

    fn remember_posted(&self, pr: &PrRef, thread: &str, comment: &Comment) {
        if comment.id.is_empty() {
            return;
        }
        let key = pr.global_comment_key(thread, &comment.id);
        if let Err(error) = self.links.remember_posted(key) {
            tracing::warn!(%error, "a posted comment's id was not persisted");
        }
    }

    /// The `git` settings of the project that contains `cwd`. In a linked
    /// worktree, what is set for the worktree itself or a folder in it, else
    /// what holds for the same folder in its repository's main checkout.
    pub(crate) fn project_git(&self, cwd: &Path) -> ProjectGit {
        let Some(config) = &self.config else {
            return ProjectGit::default();
        };
        let config = config.get();
        let found = project_git(&config, cwd);
        let Some((top, main)) = main_folder(cwd) else {
            return found;
        };
        let above = top.parent().map(|above| project_git(&config, above));
        if found.chosen() && above.is_none_or(|above| above.project != found.project) {
            return found;
        }
        let main = project_git(&config, &main);
        if main.project.is_some() { main } else { found }
    }

    /// The repository a remote names. One on a configured server is that
    /// server's whatever the hint, reached at the address it is configured
    /// with: an ssh remote says nothing of its web port.
    pub(crate) fn repository(&self, url: &str, hint: Option<Kind>) -> Option<Repo> {
        let name = |host: &str| {
            let url = url::Url::parse(&servers::base(host)).ok()?;
            url.host_str().map(str::to_owned)
        };
        for server in (self.credentials.servers)() {
            let Some(mut repo) = remote::parse_remote(url, Some(server.kind)) else {
                continue;
            };
            let ssh = !url.trim().starts_with("http");
            if repo.kind == server.kind
                && (repo.host == server.host || ssh && name(&repo.host) == name(&server.host))
            {
                repo.host = server.host;
                return Some(repo);
            }
        }
        remote::parse_remote(url, hint)
    }

    pub(crate) async fn detect(&self, cwd: &Path) -> Result<Detected> {
        let settings = self.project_git(cwd);
        let names = crate::services::workspace::git::read(cwd, &["remote"])
            .await?
            .ok_or_else(|| anyhow!("{} is not a git repository", cwd.display()))?;
        let mut remotes = Vec::new();
        for name in names.lines().map(str::trim).filter(|n| !n.is_empty()) {
            if let Some(url) =
                crate::services::workspace::git::read(cwd, &["remote", "get-url", name]).await?
            {
                let repo = self.repository(&url, settings.provider);
                remotes.push((name.to_owned(), url, repo));
            }
        }
        let chosen = settings
            .remote
            .as_deref()
            .and_then(|wanted| remotes.iter().find(|(name, ..)| name == wanted))
            .or_else(|| remotes.iter().find(|(name, ..)| name == "origin"))
            .or_else(|| remotes.first());
        let (repo, problem) = match (chosen, settings.provider) {
            (None, _) => (None, Some("This repository has no remotes".to_owned())),
            (Some((name, _, None)), _) => (
                None,
                Some(format!(
                    "Remote `{name}` is not on GitHub or Azure DevOps, nor on a GitLab or Gitea server set up in gitServers"
                )),
            ),
            (Some((name, _, Some(repo))), Some(wanted)) if repo.kind != wanted => (
                None,
                Some(format!(
                    "The project uses {} but remote `{name}` is on {}",
                    wanted.label(),
                    repo.kind.label()
                )),
            ),
            (Some((_, _, Some(repo))), _) => (Some(repo.clone()), None),
        };
        let remote = repo
            .is_some()
            .then(|| chosen.map(|(name, ..)| name.clone()))
            .flatten();
        // The full ref, stripped here: `--short` answers `heads/feat` when a
        // tag (or another ref) is also named `feat`.
        let branch =
            crate::services::workspace::git::read(cwd, &["symbolic-ref", "--quiet", "HEAD"])
                .await?
                .and_then(|head| head.strip_prefix("refs/heads/").map(str::to_owned))
                .filter(|b| !b.is_empty());
        Ok(Detected {
            settings,
            remotes,
            repo,
            remote,
            branch,
            problem,
        })
    }

    /// The open pull request for the branch checked out in `cwd`.
    pub(crate) async fn for_cwd(&self, cwd: &Path) -> Result<(Detected, Option<PullRequest>)> {
        let detected = self.detect(cwd).await?;
        let (Some(repo), Some(branch)) = (&detected.repo, &detected.branch) else {
            return Ok((detected, None));
        };
        let found = with_provider!(self, repo.kind, |p| p.for_branch(repo, branch).await)?;
        Ok((detected, found))
    }

    /// Parses a pull request URL; `hint` lets a GitHub Enterprise URL through.
    pub(crate) fn parse(&self, url: &str, hint: Option<Kind>) -> Result<PrRef> {
        remote::parse_pull_request(url, hint).ok_or_else(|| {
            anyhow!("not a GitHub, Azure DevOps, GitLab or Gitea pull request URL: {url}")
        })
    }

    /// `pr.search`: pull requests of the repository `cwd` is in.
    pub(crate) async fn search(
        &self,
        cwd: &Path,
        query: &str,
        limit: usize,
    ) -> Result<(Detected, Vec<PullRequest>)> {
        let detected = self.detect(cwd).await?;
        let Some(repo) = &detected.repo else {
            return Ok((detected, Vec::new()));
        };
        let query = PrQuery::parse(query);
        let found = with_provider!(self, repo.kind, |p| p.search(repo, &query, limit).await)?;
        Ok((detected, found))
    }

    /// The newest open pull requests of the repository `cwd` is in.
    pub(crate) async fn newest(&self, cwd: &Path) -> Result<Vec<PullRequest>> {
        let detected = self.detect(cwd).await?;
        let Some(repo) = &detected.repo else {
            bail!(
                "{}",
                detected
                    .problem
                    .as_deref()
                    .unwrap_or("its folder has no repository with pull requests")
            );
        };
        let query = PrQuery::Newest;
        with_provider!(self, repo.kind, |p| p.search(repo, &query, 50).await)
    }

    pub(crate) async fn pull_request(&self, pr: &PrRef) -> Result<PullRequest> {
        with_provider!(self, pr.repo.kind, |p| p.pull_request(pr).await)
    }

    pub(crate) async fn threads(&self, pr: &PrRef) -> Result<Threads> {
        with_provider!(self, pr.repo.kind, |p| p.threads(pr).await)
    }

    pub(crate) async fn read(&self, pr: &PrRef) -> Result<Reading> {
        with_provider!(self, pr.repo.kind, |p| p.read(pr).await)
    }

    pub(crate) async fn reply(&self, pr: &PrRef, thread: &str, body: &str) -> Result<Comment> {
        let comment = with_provider!(self, pr.repo.kind, |p| p.reply(pr, thread, body).await)?;
        self.remember_posted(pr, thread, &comment);
        Ok(comment)
    }

    pub(crate) async fn comment(&self, pr: &PrRef, body: &str) -> Result<Comment> {
        let (thread, comment) = with_provider!(self, pr.repo.kind, |p| p.comment(pr, body).await)?;
        self.remember_posted(pr, &thread, &comment);
        Ok(comment)
    }

    pub(crate) async fn set_resolved(
        &self,
        pr: &PrRef,
        thread: &str,
        resolved: bool,
    ) -> Result<()> {
        with_provider!(self, pr.repo.kind, |p| p
            .set_resolved(pr, thread, resolved)
            .await)
    }

    async fn providers(&self) -> Value {
        let (github, azure) = tokio::join!(
            credentials::status(&self.credentials, Kind::Github, "github.com"),
            credentials::status(&self.credentials, Kind::AzureDevops, "dev.azure.com"),
        );
        let mut listed = vec![github, azure];
        // The user's own servers show once they are set up.
        let config = self.config.as_ref().map(|c| c.get()).unwrap_or_default();
        for kind in servers::KINDS {
            match servers::read(&config, kind, self.home.as_deref()) {
                Ok(None) => {}
                Ok(Some(server)) => {
                    listed.push(credentials::status(&self.credentials, kind, &server.host).await)
                }
                Err(error) => listed.push(json!({
                    "id": kind.id(),
                    "label": kind.label(),
                    "cli": credentials::cli(kind),
                    "available": true,
                    "signedIn": false,
                    "install": credentials::install_hint(kind),
                    "error": error.to_string(),
                })),
            }
        }
        json!(listed)
    }

    /// `pr.detect`: the repository and provider of a working directory.
    async fn detect_cwd(self: Arc<Self>, params: Cwd) -> Result<Value> {
        Ok(self.detect(&cwd(&params.cwd)?).await?.wire())
    }

    /// `pr.forBranch`: the open pull request of a working directory's branch.
    async fn for_branch(self: Arc<Self>, params: Cwd) -> Result<Value> {
        let (detected, found) = self.for_cwd(&cwd(&params.cwd)?).await?;
        Ok(json!({"detected": detected.wire(), "pullRequest": found}))
    }

    /// `pr.search {cwd, query?, limit?}`.
    async fn search_cwd(self: Arc<Self>, params: Search) -> Result<Value> {
        let query = params.query.unwrap_or_default();
        if query.chars().count() > 200 {
            bail!("query is too long");
        }
        let limit = match params.limit {
            None => 20,
            Some(n) if (1..=50).contains(&n) => n as usize,
            Some(_) => bail!("limit must be 1-50"),
        };
        let (detected, found) = self.search(&cwd(&params.cwd)?, &query, limit).await?;
        Ok(json!({"detected": detected.wire(), "pullRequests": found}))
    }

    /// `pr.get`. What it finds also reaches the row of each session linked
    /// to the pull request, ahead of the watch's next read.
    async fn get(self: Arc<Self>, params: PullRequestCall) -> Result<Value> {
        let pr = params.pull_request(&self)?;
        // A provider that is slow to say must not hold up the page.
        let merge = tokio::time::timeout(MERGE_READ, self.merge_options(&pr));
        let (details, merge) = tokio::join!(self.pull_request(&pr), merge);
        let merge = merge.unwrap_or_else(|_| Err(anyhow!("it took too long to say")));
        let details = details?;
        match self.links.refresh(&pr, &details) {
            Ok(sessions) => {
                if let Some(refreshed) = self.refreshed.get() {
                    sessions.into_iter().for_each(|session| refreshed(session));
                }
            }
            Err(error) => tracing::warn!(%error, "pull request details were not persisted"),
        }
        let mut answer = json!(details);
        // Like the other parts: missing never costs the rest.
        match merge {
            Ok(Some(options)) => answer["merge"] = json!(options),
            Ok(None) => {}
            Err(error) => answer["merge"] = json!({"problem": error.to_string()}),
        }
        Ok(answer)
    }

    /// `pr.threads`: the review threads, with the count still unresolved.
    async fn review_threads(self: Arc<Self>, params: PullRequestCall) -> Result<Value> {
        let pr = params.pull_request(&self)?;
        let threads = self.threads(&pr).await?;
        let mut value = json!(threads);
        value["unresolved"] = json!(threads.unresolved());
        Ok(value)
    }

    /// `pr.reply`: answer one thread.
    async fn reply_to(self: Arc<Self>, params: PullRequestCall) -> Result<Value> {
        let pr = params.pull_request(&self)?;
        Ok(json!(
            self.reply(
                &pr,
                required(&params.thread_id, "threadId")?,
                body(&params.body)?
            )
            .await?
        ))
    }

    /// `pr.comment`: a top-level comment.
    async fn comment_on(self: Arc<Self>, params: PullRequestCall) -> Result<Value> {
        let pr = params.pull_request(&self)?;
        Ok(json!(self.comment(&pr, body(&params.body)?).await?))
    }

    /// `pr.resolve`: resolve or reopen one thread.
    async fn resolve(self: Arc<Self>, params: PullRequestCall) -> Result<Value> {
        let pr = params.pull_request(&self)?;
        let resolved = params
            .resolved
            .ok_or_else(|| anyhow!("resolved must be true or false"))?;
        self.set_resolved(&pr, required(&params.thread_id, "threadId")?, resolved)
            .await?;
        Ok(json!({"ok": true}))
    }

    /// `pr.checkLog`: the log of a failed check of the last commit.
    async fn check_log(self: Arc<Self>, params: CheckCall) -> Result<Value> {
        let (pr, check) = params.target(&self)?;
        self.read_check_log(&pr, check, params.before, params.lines)
            .await
    }

    /// `pr.rerunCheck`: run a failed check of the last commit again.
    async fn rerun_check(self: Arc<Self>, params: CheckCall) -> Result<Value> {
        let (pr, check) = params.target(&self)?;
        self.rerun(&pr, check).await
    }

    /// `pr.draft {cwd, base?, generate?}`.
    async fn draft(
        self: Arc<Self>,
        caller: crate::runtime::Caller,
        params: Draft,
    ) -> Result<Value> {
        let base = params
            .base
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty());
        create::draft(
            &self,
            &caller,
            &cwd(&params.cwd)?,
            base,
            params.generate.unwrap_or(false),
        )
        .await
    }

    /// `pr.create {cwd, title, body, base?, draft?, sessionId?, source?}`.
    async fn create_for_branch(self: Arc<Self>, params: Create) -> Result<Value> {
        let source = match params.source.as_deref() {
            None => links::Source::User,
            Some(wire) => match links::Source::from_wire(wire) {
                Some(source @ (links::Source::User | links::Source::Agent)) => source,
                _ => bail!("source must be 'user' or 'agent'"),
            },
        };
        let cwd = cwd(&params.cwd)?;
        create::create(
            &self,
            &cwd,
            create::Request {
                title: params.title.as_deref().unwrap_or_default(),
                body: params.body.as_deref().unwrap_or_default(),
                base: params
                    .base
                    .as_deref()
                    .map(str::trim)
                    .filter(|b| !b.is_empty()),
                draft: params.draft.unwrap_or(false),
                session: params.session_id.as_ref().map(|id| id.as_str()),
                source,
                branch: params
                    .branch
                    .as_deref()
                    .map(str::trim)
                    .filter(|b| !b.is_empty()),
            },
        )
        .await
    }
}

/// Register one pull request method as a typed handler.
fn route<P, F, Fut>(
    registrar: &mut Registrar,
    method: &'static str,
    service: &Arc<Service>,
    handler: F,
) where
    P: DeserializeOwned + Send + 'static,
    F: Fn(Arc<Service>, P) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    let service = service.clone();
    registrar.typed(method, move |_, params| handler(service.clone(), params));
}

pub(crate) fn install(registrar: &mut Registrar, service: Arc<Service>) {
    route(
        registrar,
        methods::PR_PROVIDERS,
        &service,
        |s, _: NoParams| async move { Ok(s.providers().await) },
    );
    route(registrar, methods::PR_DETECT, &service, Service::detect_cwd);
    route(
        registrar,
        methods::PR_FOR_BRANCH,
        &service,
        Service::for_branch,
    );
    route(registrar, methods::PR_SEARCH, &service, Service::search_cwd);
    route(registrar, methods::PR_GET, &service, Service::get);
    route(
        registrar,
        methods::PR_THREADS,
        &service,
        Service::review_threads,
    );
    route(
        registrar,
        methods::PR_DIFF,
        &service,
        |s, params: PullRequestCall| async move { diff::diff(&s, &params.pull_request(&s)?).await },
    );
    route(registrar, methods::PR_REPLY, &service, Service::reply_to);
    route(
        registrar,
        methods::PR_COMMENT,
        &service,
        Service::comment_on,
    );
    route(registrar, methods::PR_RESOLVE, &service, Service::resolve);
    route(
        registrar,
        methods::PR_CHECK_LOG,
        &service,
        Service::check_log,
    );
    route(
        registrar,
        methods::PR_RERUN_CHECK,
        &service,
        Service::rerun_check,
    );
    route(
        registrar,
        methods::PR_CREATE,
        &service,
        Service::create_for_branch,
    );
    route(
        registrar,
        methods::PR_INBOX,
        &service,
        |s, params| async move { inbox::inbox(&s, params).await },
    );
    let reviews = service.clone();
    registrar.typed(methods::PR_SUBMIT_REVIEW, move |caller, params| {
        review::submit(reviews.clone(), caller, params)
    });
    let merges = service.clone();
    registrar.typed(methods::PR_MERGE, move |caller, params| {
        merge::merge(merges.clone(), caller, params)
    });
    let ready = service.clone();
    registrar.typed(methods::PR_MARK_READY, move |caller, params| {
        merge::mark_ready(ready.clone(), caller, params)
    });
    // The draft reads the caller: generating one needs create authority.
    let drafts = service.clone();
    registrar.typed(methods::PR_DRAFT, move |caller, params: Draft| {
        drafts.clone().draft(caller, params)
    });
}

/// No parameters (anything sent is ignored).
#[derive(Deserialize)]
struct NoParams {}

/// `{ cwd }`: `pr.detect`, `pr.forBranch`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Cwd {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
}

/// `{ cwd, query?, limit? }`: `pr.search`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Search {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    query: Option<String>,
    #[serde(deserialize_with = "lenient")]
    limit: Option<u64>,
}

/// `{ cwd, base?, generate? }`: `pr.draft`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Draft {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    base: Option<String>,
    #[serde(deserialize_with = "lenient")]
    generate: Option<bool>,
}

/// `{ cwd, title, body, base?, draft?, sessionId?, source? }`: `pr.create`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Create {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    title: Option<String>,
    #[serde(deserialize_with = "lenient")]
    body: Option<String>,
    #[serde(deserialize_with = "lenient")]
    base: Option<String>,
    #[serde(deserialize_with = "lenient")]
    draft: Option<bool>,
    #[serde(deserialize_with = "lenient")]
    session_id: Option<workspacer_kernel::SessionId>,
    #[serde(deserialize_with = "lenient")]
    source: Option<String>,
    /// The branch the caller expects to be checked out.
    #[serde(deserialize_with = "lenient")]
    branch: Option<String>,
}

/// `{ url, provider?, … }`: a method on one pull request. `pr.reply` adds
/// `threadId` and `body`, `pr.comment` adds `body`, `pr.resolve` adds
/// `threadId` and `resolved`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct PullRequestCall {
    #[serde(deserialize_with = "lenient")]
    url: Option<String>,
    #[serde(deserialize_with = "lenient")]
    provider: Option<String>,
    #[serde(deserialize_with = "lenient")]
    thread_id: Option<String>,
    #[serde(deserialize_with = "lenient")]
    body: Option<String>,
    #[serde(deserialize_with = "lenient")]
    resolved: Option<bool>,
}

impl PullRequestCall {
    /// The pull request `url` names, read with the `provider` hint.
    fn pull_request(&self, service: &Service) -> Result<PrRef> {
        let url = required(&self.url, "url")?;
        service.parse(url, provider_hint(self.provider.as_deref())?)
    }
}

/// `pr.checkLog` and `pr.rerunCheck`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct CheckCall {
    #[serde(deserialize_with = "lenient")]
    url: Option<String>,
    #[serde(deserialize_with = "lenient")]
    provider: Option<String>,
    /// The check's id or name; the only failed one when left out.
    #[serde(deserialize_with = "lenient")]
    check: Option<String>,
    #[serde(deserialize_with = "lenient")]
    before: Option<usize>,
    #[serde(deserialize_with = "lenient")]
    lines: Option<usize>,
}

impl CheckCall {
    fn target(&self, service: &Service) -> Result<(PrRef, Option<&str>)> {
        let url = required(&self.url, "url")?;
        let pr = service.parse(url, provider_hint(self.provider.as_deref())?)?;
        let check = self.check.as_deref().map(str::trim);
        Ok((pr, check.filter(|check| !check.is_empty())))
    }
}

fn provider_hint(id: Option<&str>) -> Result<Option<Kind>> {
    id.map(|id| Kind::from_id(id).ok_or_else(|| anyhow!("unknown provider {id}")))
        .transpose()
}

/// A required text parameter, trimmed.
fn required<'a, T: AsRef<str>>(value: &'a Option<T>, key: &str) -> Result<&'a str> {
    value
        .as_ref()
        .map(<T as AsRef<str>>::as_ref)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| anyhow!("{key} is required"))
}

fn body(body: &Option<String>) -> Result<&str> {
    let body = required(body, "body")?;
    if body.len() > 64 * 1024 {
        bail!("comment is too long");
    }
    Ok(body)
}

/// An ambient host path: canonicalized once, and that spelling is what git
/// runs in.
fn cwd(cwd: &Option<ProjectPath>) -> Result<PathBuf> {
    let path = PathBuf::from(required(cwd, "cwd")?);
    if !path.is_absolute() {
        bail!("cwd must be an absolute directory");
    }
    let path = crate::services::platform::paths::canonicalize(&path)?;
    if !path.is_dir() {
        bail!("cwd must be a directory");
    }
    Ok(path)
}

/// The linked worktree `cwd` is in, and where `cwd` would be in the main
/// checkout, which may be on a branch without that folder.
fn main_folder(cwd: &Path) -> Option<(PathBuf, PathBuf)> {
    let (top, _) = linked_worktree(cwd).ok()??;
    let inside = std::fs::canonicalize(cwd).ok()?;
    let main = main_checkout(&top)?.join(inside.strip_prefix(&top).ok()?);
    Some((top, main))
}

/// Reads `projects.<key>.git` for the project containing `cwd`: the deepest
/// one with a choice, when projects nest. That a session was started in a
/// folder makes it a project too, with nothing chosen; for the top of a
/// repository, that is the choice "Automatic".
pub(crate) fn project_git(config: &Value, cwd: &Path) -> ProjectGit {
    // Slashes either way, a resolved Windows path's `\\?\` prefix and (on
    // Windows) any case name the same directory.
    let fold = |path: &str| -> String {
        let text = plain_path(path).replace('\\', "/");
        let text = text.trim_end_matches('/');
        if cfg!(windows) {
            text.to_ascii_lowercase()
        } else {
            text.to_owned()
        }
    };
    let target = fold(&cwd.to_string_lossy());
    config["projects"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| {
            let root = fold(key);
            !root.is_empty()
                && (target == root
                    || target
                        .strip_prefix(&root)
                        .is_some_and(|rest| rest.starts_with('/')))
        })
        .map(|(key, project)| {
            let git = &project["git"];
            let settings = ProjectGit {
                project: Some(ProjectPath::new(key.as_str())),
                provider: git["provider"].as_str().and_then(Kind::from_id),
                remote: git["remote"]
                    .as_str()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .map(str::to_owned),
            };
            let decides = settings.chosen() || Path::new(key).join(".git").exists();
            (decides, key.len(), settings)
        })
        .max_by_key(|(decides, depth, _)| (*decides, *depth))
        .map(|(.., settings)| settings)
        .unwrap_or_default()
}

#[cfg(test)]
mod diff_tests;
#[cfg(test)]
mod forge_merge_tests;
#[cfg(test)]
mod forge_tests;
#[cfg(test)]
pub(crate) mod live_tests;
#[cfg(test)]
pub(crate) mod tests;
