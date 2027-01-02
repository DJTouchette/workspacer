//! Proposing a branch as a pull request: `pr.draft` and `pr.create`.
//!
//! `pr.draft {cwd, base?, generate?}` proposes a title and description from
//! the commits the branch has that its base lacks, plus a diffstat. It is
//! mechanical; `generate: true` asks the cheap automatic-title harness and
//! model (`agents.autoTitle`) to write it instead, and falls back to the
//! mechanical draft (saying why in `modelError`) when titles are off, the
//! model fails, or it takes longer than a minute. Generation spends model
//! time, so it needs a caller that may create pull requests. Either way the
//! ticket attached to the folder's session is named in both. `uncommitted`
//! counts the changed files no commit has, which a pull request leaves out.
//!
//! `pr.create {cwd, title, body, base?, draft?, sessionId?, source?}` opens a
//! pull request for the checked-out branch:
//!
//! 1. Refusals come first, before any push or provider write: a detached
//!    HEAD, the default branch itself, a branch that is its own base, or a
//!    branch with nothing its base lacks.
//! 2. An open pull request for the branch (same repository, never a fork's
//!    branch of the same name) is returned as it is, `created: false`.
//! 3. The branch is published when the remote lacks commits: always
//!    `git push [-u] <remote> refs/heads/<branch>:refs/heads/<branch>` to the
//!    remote `pr.detect` chose, never forced and never a bare `git push`,
//!    whatever `push.default` or the branch's upstream say. `-u` is added
//!    when the upstream is missing or is not `<remote>/<branch>`.
//! 4. The provider opens it (GitHub GraphQL `createPullRequest`, Azure DevOps
//!    `POST pullrequests`); a create that lost a race to another one returns
//!    the winner, `created: false`.
//! 5. With `sessionId`, the session is linked to it through Sessions' own
//!    checks (`Sessions::link_opened_pull_request`).
use super::{
    Detected, GitProvider, NewPullRequest, Service,
    links::Source,
    model::PullRequest,
    remote::{Kind, Repo},
};
use crate::runtime::Caller;
use crate::services::workspace::git;
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::{future::Future, path::Path, pin::Pin, sync::Arc, time::Duration};
use workspacer_kernel::methods;

/// A pull request title: one line of at most this many characters.
pub(crate) const TITLE_MAX: usize = 256;
/// A pull request description: at most 64 KiB.
pub(crate) const BODY_MAX: usize = 64 * 1024;
/// How long a generated draft may take before the mechanical one is used.
pub(crate) const GENERATE_TIMEOUT: Duration = Duration::from_secs(60);
/// Commits read for a draft.
const COMMITS_MAX: usize = 50;

/// What a model wrote for a draft, and who wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Written {
    pub provider: String,
    pub model: Option<String>,
    /// The text, or why there is none.
    pub text: Result<String, String>,
}

/// Writes a pull request description with the cheap automatic-title harness
/// and model. The shell's provider utilities in production; tests stand in.
pub(crate) trait DraftWriter: Send + Sync {
    /// `agents.autoTitle.enabled`.
    fn enabled(&self) -> bool;
    fn write<'a>(&'a self, prompt: &'a str) -> Pin<Box<dyn Future<Output = Written> + Send + 'a>>;
}

impl DraftWriter for crate::services::shell::provider_utilities::Service {
    fn enabled(&self) -> bool {
        self.titles_enabled()
    }
    fn write<'a>(&'a self, prompt: &'a str) -> Pin<Box<dyn Future<Output = Written> + Send + 'a>> {
        Box::pin(async move {
            let outcome = self.write_pull_request(prompt).await;
            Written {
                provider: outcome.provider,
                model: outcome.model,
                text: outcome.text.map_err(str::to_owned),
            }
        })
    }
}

/// Links a session to the pull request `pr.create` opened or found (see
/// `Sessions::link_opened_pull_request`): `{ok, pullRequest}` or
/// `{ok: false, error}`. The last argument: it was opened just now, not found.
pub(crate) type OpenedLinker = Arc<
    dyn Fn(String, PullRequest, Source, bool) -> Pin<Box<dyn Future<Output = Result<Value>> + Send>>
        + Send
        + Sync,
>;

/// A ticket attached to a session, as a pull request names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ticket {
    /// `PROJ-7`, `owner/repo#12`.
    pub key: String,
    pub url: Option<String>,
}
/// The tickets attached to the sessions working in a folder (see
/// `Sessions::tickets_in`).
pub(crate) type TicketLookup = Arc<dyn Fn(&Path) -> Vec<Ticket> + Send + Sync>;

/// Whether `caller` may create pull requests: what generation of a draft
/// requires, since it spends model time on the user's account.
pub(crate) fn may_create(caller: &Caller) -> bool {
    caller.trusted
        || !caller.plugin_id.is_empty()
        || crate::auth::Scope::parse(&caller.scope).is_ok_and(|scope| {
            scope
                .methods()
                .iter()
                .any(|pattern| crate::protocol::matches(pattern, methods::PR_CREATE))
        })
}

/// A branch (or remote) name as git would accept it, and safe to place in
/// argv and in hub-built refs: nothing that reads as an option, a revision
/// expression or a path escape.
pub(crate) fn check_name(name: &str, what: &str) -> Result<()> {
    let bad = name.is_empty()
        || name.len() > 255
        || name.starts_with(['-', '/', '.'])
        || name.ends_with(['/', '.'])
        || name.ends_with(".lock")
        || name == "@"
        || name.contains("..")
        || name.contains("@{")
        || name.contains("//")
        || name.contains("/.")
        || name
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c));
    if bad {
        bail!("{what} is not a valid branch name");
    }
    Ok(())
}

/// One line of at most [`TITLE_MAX`] characters.
pub(crate) fn check_title(title: &str) -> Result<&str> {
    let title = title.trim();
    if title.is_empty() {
        bail!("title is required");
    }
    if title.contains(['\n', '\r']) {
        bail!("title must be one line");
    }
    if title.chars().count() > TITLE_MAX {
        bail!("title is longer than {TITLE_MAX} characters");
    }
    Ok(title)
}

pub(crate) fn check_body(body: &str) -> Result<&str> {
    if body.len() > BODY_MAX {
        bail!("description is longer than 64 KiB");
    }
    Ok(body.trim())
}

async fn ref_exists(cwd: &Path, reference: &str) -> Result<bool> {
    Ok(git::read(
        cwd,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{reference}^{{commit}}"),
        ],
    )
    .await?
    .is_some_and(|hash| !hash.is_empty()))
}

async fn count(cwd: &Path, range: &str) -> Result<u64> {
    let text = git::read(cwd, &["rev-list", "--count", range])
        .await?
        .ok_or_else(|| anyhow!("git could not count the commits in {range}"))?;
    text.trim()
        .parse()
        .map_err(|_| anyhow!("git counted {text:?} commits"))
}

/// The repository's default branch: `<remote>/HEAD`, else what the provider
/// says, else a local `main` or `master`.
pub(crate) async fn default_branch(
    service: &Service,
    cwd: &Path,
    detected: &Detected,
) -> Result<Option<String>> {
    if let Some(remote) = &detected.remote
        && let Some(head) = git::read(
            cwd,
            &[
                "symbolic-ref",
                "--quiet",
                &format!("refs/remotes/{remote}/HEAD"),
            ],
        )
        .await?
        && let Some(name) = head.strip_prefix(&format!("refs/remotes/{remote}/"))
        && check_name(name, "default branch").is_ok()
    {
        return Ok(Some(name.to_owned()));
    }
    if let Some(repo) = &detected.repo
        && let Ok(Some(name)) = with_provider!(service, repo.kind, |p| p.default_branch(repo).await)
        && check_name(&name, "default branch").is_ok()
    {
        return Ok(Some(name));
    }
    for name in ["main", "master"] {
        if ref_exists(cwd, &format!("refs/heads/{name}")).await? {
            return Ok(Some(name.to_owned()));
        }
    }
    Ok(None)
}

/// What a draft or a create works from. `problem` is the first reason the
/// branch cannot be proposed; everything found before it is filled in.
#[derive(Clone, Debug, Default)]
pub(crate) struct Plan {
    pub repo: Option<Repo>,
    pub remote: Option<String>,
    pub branch: Option<String>,
    pub base: Option<String>,
    pub default_branch: Option<String>,
    /// `refs/remotes/<remote>/<base>`, else `refs/heads/<base>`.
    pub base_ref: Option<String>,
    /// Commits on the branch that the base lacks.
    pub ahead: u64,
    pub problem: Option<String>,
}

impl Plan {
    /// Everything a create needs, or the problem as an error.
    fn ready(&self) -> Result<(&Repo, &str, &str, &str, &str)> {
        if let Some(problem) = &self.problem {
            bail!("{problem}");
        }
        match (
            &self.repo,
            &self.remote,
            &self.branch,
            &self.base,
            &self.base_ref,
        ) {
            (Some(repo), Some(remote), Some(branch), Some(base), Some(base_ref)) => {
                Ok((repo, remote, branch, base, base_ref))
            }
            _ => bail!("the branch cannot be proposed"),
        }
    }
}

/// Work out the branch, its remote and its base for `cwd`. `base` is the
/// caller's choice, already checked.
pub(crate) async fn plan(service: &Service, cwd: &Path, base: Option<&str>) -> Result<Plan> {
    let detected = service.detect(cwd).await?;
    let mut plan = Plan {
        repo: detected.repo.clone(),
        remote: detected.remote.clone(),
        branch: detected.branch.clone(),
        ..Default::default()
    };
    let refuse = |mut plan: Plan, problem: String| {
        plan.problem = Some(problem);
        Ok(plan)
    };
    if let Some(problem) = &detected.problem {
        return refuse(plan, problem.clone());
    }
    let Some(branch) = detected.branch.clone() else {
        return refuse(
            plan,
            "HEAD is detached: check out a branch to propose it".into(),
        );
    };
    if check_name(&branch, "The checked-out branch").is_err() {
        return refuse(plan, format!("Branch {branch:?} cannot be proposed"));
    }
    let Some(remote) = detected.remote.clone() else {
        return refuse(plan, "This repository has no usable remote".into());
    };
    if check_name(&remote, "remote").is_err() {
        return refuse(plan, format!("Remote {remote:?} cannot be pushed to"));
    }
    // The caller's base needs no lookup to refuse the branch itself.
    if base == Some(branch.as_str()) {
        plan.base = Some(branch.clone());
        return refuse(plan, format!("{branch} cannot be its own base"));
    }
    plan.default_branch = default_branch(service, cwd, &detected).await?;
    if plan.default_branch.as_deref() == Some(branch.as_str()) {
        return refuse(
            plan,
            format!("{branch} is the default branch: create a branch for the change first"),
        );
    }
    plan.base = base.map(str::to_owned).or(plan.default_branch.clone());
    let Some(base) = plan.base.clone() else {
        return refuse(
            plan,
            "The repository's default branch is unknown: choose a base branch".into(),
        );
    };
    if base == branch {
        return refuse(plan, format!("{branch} cannot be its own base"));
    }
    for candidate in [
        format!("refs/remotes/{remote}/{base}"),
        format!("refs/heads/{base}"),
    ] {
        if ref_exists(cwd, &candidate).await? {
            plan.base_ref = Some(candidate);
            break;
        }
    }
    let Some(base_ref) = plan.base_ref.clone() else {
        return refuse(
            plan,
            format!("Base branch {base} is neither on {remote} nor local"),
        );
    };
    plan.ahead = count(cwd, &format!("{base_ref}..HEAD")).await?;
    if plan.ahead == 0 {
        return refuse(
            plan,
            format!("Nothing to propose: {branch} has no commits that {base} lacks"),
        );
    }
    Ok(plan)
}

/// One commit of a draft, oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Commit {
    pub hash: String,
    pub subject: String,
    pub body: String,
}

async fn commits(cwd: &Path, base_ref: &str) -> Result<Vec<Commit>> {
    let limit = COMMITS_MAX.to_string();
    let text = git::read(
        cwd,
        &[
            "log",
            "-n",
            &limit,
            "--format=%h%x00%s%x00%b%x1e",
            &format!("{base_ref}..HEAD"),
        ],
    )
    .await?
    .unwrap_or_default();
    let mut commits: Vec<Commit> = text
        .split('\x1e')
        .filter_map(|record| {
            let mut fields = record.trim_start_matches('\n').splitn(3, '\0');
            let hash = fields.next()?.trim().to_owned();
            let subject = fields.next()?.trim().to_owned();
            let body = fields.next().unwrap_or_default().trim().to_owned();
            (!hash.is_empty()).then_some(Commit {
                hash,
                subject,
                body,
            })
        })
        .collect();
    commits.reverse();
    Ok(commits)
}

async fn diffstat(cwd: &Path, base_ref: &str) -> Result<(String, String)> {
    let range = format!("{base_ref}...HEAD");
    let stat = git::read(cwd, &["diff", "--stat=100", "--stat-count=60", &range])
        .await?
        .unwrap_or_default();
    let short = git::read(cwd, &["diff", "--shortstat", &range])
        .await?
        .unwrap_or_default();
    Ok((clip(&stat, 8 * 1024), short.trim().to_owned()))
}

fn clip(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        return text.to_owned();
    }
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

fn clip_chars(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((end, _)) => text[..end].trim_end().to_owned(),
        None => text.to_owned(),
    }
}

/// "feature/add-login_page" → "Add login page".
fn humanize(branch: &str) -> String {
    let leaf = branch.rsplit('/').next().unwrap_or(branch);
    let words = leaf
        .split(['-', '_'])
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => branch.to_owned(),
    }
}

/// A description cut to what the provider takes: Azure DevOps' character
/// limit, and never more than [`BODY_MAX`] bytes.
fn fit_body(body: &str, kind: Option<Kind>) -> String {
    let body = match kind {
        Some(Kind::AzureDevops) => clip_chars(body, super::azure::DESCRIPTION_LIMIT),
        _ => body.to_owned(),
    };
    if body.len() <= BODY_MAX {
        return body;
    }
    let mut end = BODY_MAX;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    body[..end].to_owned()
}

/// The mechanical draft: one commit names the pull request after itself;
/// several are listed under a title made from the branch name.
pub(crate) fn mechanical(
    branch: &str,
    commits: &[Commit],
    short: &str,
    kind: Option<Kind>,
) -> (String, String) {
    let title = match commits {
        [only] if !only.subject.is_empty() => only.subject.clone(),
        _ => humanize(branch),
    };
    let mut body = String::new();
    if let [only] = commits
        && !only.body.is_empty()
    {
        body.push_str(&only.body);
        body.push_str("\n\n");
    }
    if commits.len() > 1 {
        body.push_str("## Commits\n\n");
        for commit in commits {
            body.push_str(&format!("- {}\n", commit.subject));
        }
        body.push('\n');
    }
    if !short.is_empty() {
        body.push_str(&format!("## Changes\n\n{short}\n"));
    }
    (
        clip_chars(title.lines().next().unwrap_or_default().trim(), TITLE_MAX),
        fit_body(body.trim(), kind),
    )
}

/// A key as words in a branch name: "PROJ-7" → "proj 7".
fn words(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The one ticket a branch is for: the one its folder's sessions carry, or
/// of several, the one the branch is named after. None when that is unsure.
fn branch_ticket(tickets: Vec<Ticket>, branch: &str) -> Option<Ticket> {
    let mut known: Vec<Ticket> = Vec::new();
    for ticket in tickets {
        if !known
            .iter()
            .any(|t| t.key.eq_ignore_ascii_case(&ticket.key))
        {
            known.push(ticket);
        }
    }
    if known.len() > 1 {
        let branch = format!(" {} ", words(branch));
        known.retain(|t| branch.contains(&format!(" {} ", words(&t.key))));
    }
    match known.len() {
        1 => known.pop(),
        _ => None,
    }
}

/// Name `ticket` in a draft: its key opens the title, which is what trackers
/// link by, and the description ends with its address.
fn name_ticket(
    (title, body): (String, String),
    ticket: &Ticket,
    kind: Option<Kind>,
) -> (String, String) {
    let key = ticket.key.as_str();
    // Only a key that reads as one: not `owner/repo#12`, nor a web address.
    let short = !key.contains(['/', '#', ':', ' ']);
    let named = title.to_lowercase().contains(&key.to_lowercase());
    let title = if !short || named {
        title
    } else {
        // "Proj 7 fix login", from the branch's name, says it already.
        let spelled = format!("{} ", words(key));
        let rest = title
            .split_at_checked(spelled.len())
            .filter(|(start, rest)| start.eq_ignore_ascii_case(&spelled) && !rest.trim().is_empty())
            .map_or(title.as_str(), |(_, rest)| rest.trim());
        clip_chars(&format!("{key}: {rest}"), TITLE_MAX)
    };
    let line = match &ticket.url {
        Some(url) if body.contains(url.as_str()) => return (title, body),
        Some(url) => format!("Ticket: [{key}]({url})"),
        None if named || short => return (title, body),
        None => format!("Ticket: {key}"),
    };
    // Room for the line is kept: a long description is cut before it.
    let limit = match kind {
        Some(Kind::AzureDevops) => super::azure::DESCRIPTION_LIMIT,
        _ => BODY_MAX,
    };
    let room = limit.saturating_sub(line.chars().count() + 2);
    let body = clip_chars(&body, room);
    let body = match body.is_empty() {
        true => line,
        false => format!("{body}\n\n{line}"),
    };
    (title, fit_body(&body, kind))
}

/// The instructions for a generated draft, over bounded material.
fn prompt(branch: &str, base: &str, commits: &[Commit], stat: &str) -> String {
    let mut log = String::new();
    for commit in commits {
        log.push_str(&format!("- {}\n", commit.subject));
        if !commit.body.is_empty() {
            for line in commit.body.lines() {
                log.push_str(&format!("  {line}\n"));
            }
        }
    }
    format!(
        "Write a pull request title and description for merging branch `{branch}` into `{base}`.\n\
         Reply with the title on the first line (plain text, at most 72 characters, no prefix), \
         then a blank line, then the description in Markdown: what changed and why, in a few \
         short paragraphs or bullets. Describe only what the commits and the diffstat show; \
         do not invent tests, issues or results.\n\n\
         Commits, oldest first:\n{}\n\nDiffstat:\n{}\n",
        clip(&log, 12 * 1024),
        clip(stat, 4 * 1024)
    )
}

/// A model's reply as a title and a body; None when it has no title.
pub(crate) fn parse_written(raw: &str, kind: Option<Kind>) -> Option<(String, String)> {
    let raw = raw.trim();
    let (first, rest) = raw.split_once('\n').unwrap_or((raw, ""));
    let title = first
        .trim()
        .trim_start_matches(|c: char| c == '#' || c.is_whitespace())
        .trim_start_matches("Title:")
        .trim_start_matches("TITLE:")
        .trim()
        .trim_matches(|c| "\"'`".contains(c))
        .trim();
    if title.is_empty() {
        return None;
    }
    Some((clip_chars(title, TITLE_MAX), fit_body(rest.trim(), kind)))
}

/// `pr.draft`.
pub(crate) async fn draft(
    service: &Service,
    caller: &Caller,
    cwd: &Path,
    base: Option<&str>,
    generate: bool,
) -> Result<Value> {
    draft_within(service, caller, cwd, base, generate, GENERATE_TIMEOUT).await
}

/// `pr.draft` with the model given `deadline` to answer.
pub(crate) async fn draft_within(
    service: &Service,
    caller: &Caller,
    cwd: &Path,
    base: Option<&str>,
    generate: bool,
    deadline: Duration,
) -> Result<Value> {
    if generate && !may_create(caller) {
        bail!(
            "writing a pull request description needs a credential that can create pull requests"
        );
    }
    if let Some(base) = base {
        check_name(base, "base")?;
    }
    let plan = plan(service, cwd, base).await?;
    // Only commits are proposed: the form says what would be left out. Not
    // knowing is no reason to have no draft.
    let uncommitted = git::uncommitted(cwd).await.ok();
    let mut reply = json!({
        "branch": plan.branch,
        "base": plan.base,
        "defaultBranch": plan.default_branch,
        "remote": plan.remote,
        "provider": plan.repo.as_ref().map(|r| r.kind),
        "repo": plan.repo.as_ref().map(Repo::display),
        "ahead": plan.ahead,
        "problem": plan.problem,
        "uncommitted": uncommitted,
        "generated": false,
    });
    let (Some(branch), Some(base), Some(base_ref), None) =
        (&plan.branch, &plan.base, &plan.base_ref, &plan.problem)
    else {
        return Ok(reply);
    };
    let kind = plan.repo.as_ref().map(|r| r.kind);
    let commits = commits(cwd, base_ref).await?;
    let (stat, short) = diffstat(cwd, base_ref).await?;
    let ticket = service
        .ticket_lookup
        .get()
        .and_then(|lookup| branch_ticket(lookup(cwd), branch));
    let named = |draft: (String, String)| match &ticket {
        Some(ticket) => name_ticket(draft, ticket, kind),
        None => draft,
    };
    let (title, body) = named(mechanical(branch, &commits, &short, kind));
    reply["title"] = json!(title);
    reply["body"] = json!(body);
    reply["commits"] = json!(
        commits
            .iter()
            .map(|c| json!({"hash": c.hash, "subject": c.subject}))
            .collect::<Vec<_>>()
    );
    reply["diffstat"] = json!(short);
    if !generate {
        return Ok(reply);
    }
    let error = match &service.writer {
        None => Some("no model is available on this hub".to_owned()),
        Some(writer) if !writer.enabled() => {
            Some("automatic titles are off (agents.autoTitle.enabled)".to_owned())
        }
        Some(writer) => {
            let prompt = prompt(branch, base, &commits, &stat);
            match tokio::time::timeout(deadline, writer.write(&prompt)).await {
                Err(_) => Some(format!(
                    "the model took longer than {} seconds",
                    deadline.as_secs_f32().round()
                )),
                Ok(written) => {
                    reply["modelProvider"] = json!(written.provider);
                    reply["model"] = json!(written.model);
                    match written.text {
                        Err(reason) => Some(reason),
                        Ok(text) => match parse_written(&text, kind) {
                            None => Some("the model wrote no title".to_owned()),
                            Some(written) => {
                                let (title, body) = named(written);
                                reply["title"] = json!(title);
                                reply["body"] = json!(body);
                                reply["generated"] = json!(true);
                                None
                            }
                        },
                    }
                }
            }
        }
    };
    if let Some(error) = error {
        reply["modelError"] = json!(error);
    }
    Ok(reply)
}

/// `pr.create`'s checked parameters.
pub(crate) struct Request<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub base: Option<&'a str>,
    pub draft: bool,
    pub session: Option<&'a str>,
    pub source: Source,
    /// The branch the caller proposed (Review's form): the create is
    /// refused when another one is checked out by now.
    pub branch: Option<&'a str>,
}

/// The branch's upstream as `(remote, merge ref)`, when it has one.
async fn upstream(cwd: &Path, branch: &str) -> Result<Option<(String, String)>> {
    let text = git::read(
        cwd,
        &[
            "for-each-ref",
            "--format=%(upstream:remotename) %(upstream:remoteref)",
            &format!("refs/heads/{branch}"),
        ],
    )
    .await?
    .unwrap_or_default();
    Ok(text
        .trim()
        .split_once(' ')
        .filter(|(remote, merge)| !remote.is_empty() && !merge.is_empty())
        .map(|(remote, merge)| (remote.to_owned(), merge.to_owned())))
}

/// What publishing did: `(published, pushed)`. `published` is the branch's
/// first appearance on the remote. Whether there is anything to push is
/// asked of the remote itself ([`git::remote_branch`]), never read from a
/// `refs/remotes/<remote>/<branch>` that may be stale (a branch deleted on
/// the remote after a merge still has one). When the remote cannot be asked
/// (no credential for a read), the push is tried anyway and its own error
/// is the answer.
pub(crate) async fn publish(cwd: &Path, remote: &str, branch: &str) -> Result<(bool, bool)> {
    let local = format!("refs/heads/{branch}");
    let on_remote = match git::remote_branch(cwd, remote, branch).await {
        Ok(Some(tip)) => {
            // Already there, or the remote is ahead (`--is-ancestor` fails
            // for a commit this repository has never fetched: push then,
            // and let git refuse a non-fast-forward).
            if git::read(cwd, &["merge-base", "--is-ancestor", &local, &tip])
                .await?
                .is_some()
            {
                return Ok((false, false));
            }
            Some(true)
        }
        Ok(None) => Some(false),
        Err(_) => None,
    };
    let tracked =
        upstream(cwd, branch).await? == Some((remote.to_owned(), format!("refs/heads/{branch}")));
    git::publish_branch(cwd, remote, branch, !tracked).await?;
    Ok((on_remote == Some(false), true))
}

fn created_reply(pull_request: &PullRequest, created: bool) -> Value {
    json!({
        "created": created,
        "number": pull_request.number,
        "url": pull_request.url,
        "title": pull_request.title,
        "state": pull_request.state,
        "pullRequest": pull_request,
    })
}

/// `pr.create`.
pub(crate) async fn create(service: &Service, cwd: &Path, request: Request<'_>) -> Result<Value> {
    let title = check_title(request.title)?;
    let body = check_body(request.body)?;
    if let Some(base) = request.base {
        check_name(base, "base")?;
    }
    let plan = plan(service, cwd, request.base).await?;
    let (repo, remote, branch, base, _) = plan.ready()?;
    if let Some(expected) = request.branch
        && expected != branch
    {
        bail!(
            "{branch} is checked out now, not {expected}. Nothing was pushed or opened; review {branch} and try again."
        );
    }
    if repo.kind == Kind::AzureDevops && body.chars().count() > super::azure::DESCRIPTION_LIMIT {
        bail!(
            "Azure DevOps pull request descriptions are at most {} characters",
            super::azure::DESCRIPTION_LIMIT
        );
    }
    let existing = with_provider!(service, repo.kind, |p| p.for_branch(repo, branch).await)?;
    let (mut reply, pull_request) = match existing {
        Some(found) => {
            // An agent that committed fixes and asks again gets them pushed;
            // a push that fails does not hide the pull request it asked for.
            let mut reply = created_reply(&found, false);
            match publish(cwd, remote, branch).await {
                Ok((published, pushed)) => {
                    reply["published"] = json!(published);
                    reply["pushed"] = json!(pushed);
                }
                Err(error) => {
                    reply["published"] = json!(false);
                    reply["pushed"] = json!(false);
                    reply["pushError"] = json!(error.to_string());
                }
            }
            (reply, found)
        }
        None => {
            let (published, pushed) = publish(cwd, remote, branch).await?;
            let new = NewPullRequest {
                head: branch,
                base,
                title,
                body,
                draft: request.draft,
            };
            let made = with_provider!(service, repo.kind, |p| p.create(repo, &new).await);
            let (mut reply, pull_request) = match made {
                Ok(made) => (created_reply(&made, true), made),
                Err(error) => {
                    // Another create for the branch got there first.
                    match with_provider!(service, repo.kind, |p| p.for_branch(repo, branch).await) {
                        Ok(Some(found)) => (created_reply(&found, false), found),
                        _ => return Err(error),
                    }
                }
            };
            reply["published"] = json!(published);
            reply["pushed"] = json!(pushed);
            (reply, pull_request)
        }
    };
    if let Some(session) = request.session.map(str::trim).filter(|s| !s.is_empty()) {
        let linked = match service.opened_linker.get() {
            None => Err(anyhow!("sessions are not available on this hub")),
            Some(link) => {
                let created = reply["created"] == true;
                link(session.to_owned(), pull_request, request.source, created).await
            }
        };
        match linked {
            Ok(value) if value["ok"] == true => reply["link"] = value["pullRequest"].clone(),
            Ok(value) => {
                reply["linkError"] = json!(value["error"].as_str().unwrap_or("not linked"))
            }
            Err(error) => reply["linkError"] = json!(error.to_string()),
        }
    }
    Ok(reply)
}

#[path = "create_tests.rs"]
#[cfg(test)]
mod tests;
