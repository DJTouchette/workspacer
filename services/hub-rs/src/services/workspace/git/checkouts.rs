//! A project's worktrees and what each still holds: `worktrees.list`,
//! `worktrees.check`, and `git.updateDefault`. Nothing here removes one.
use super::freshness::{REVIEW_TIMEOUT, apart, commit_of, tracking};
use super::*;
use workspacer_kernel::ProjectPath;

/// The most worktrees looked into, and how many at once: each is a `git
/// status` of its own.
const WORKTREES_MAX: usize = 60;
const AT_ONCE: usize = 4;
/// The most branches without a folder named.
const LEFTOVERS_MAX: usize = 20;

/// One entry of `git worktree list`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::services::workspace) struct Checkout {
    pub path: PathBuf,
    /// None when HEAD is detached.
    pub branch: Option<String>,
    /// The repository's own folder, not one added to it.
    pub main: bool,
}

/// Every folder the repository of `root` has a branch checked out in, its own
/// first. A folder that was deleted stays listed until git prunes it.
pub(in crate::services::workspace) async fn every(root: &Path) -> Result<Vec<Checkout>> {
    let listed = run(root, &args(&["worktree", "list", "--porcelain"])).await?;
    if !listed.ok {
        return Err(read_error(&listed, "git worktree list failed"));
    }
    let mut found: Vec<Checkout> = Vec::new();
    let mut bare = false;
    for line in listed.stdout.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            let path = PathBuf::from(path);
            found.push(Checkout {
                path: paths::canonicalize(&path).unwrap_or(path),
                main: found.is_empty(),
                ..Default::default()
            });
        } else if line == "bare" {
            bare = true;
        } else if let (Some(last), Some(branch)) =
            (found.last_mut(), line.strip_prefix("branch refs/heads/"))
        {
            last.branch = Some(branch.to_owned());
        }
    }
    if bare && !found.is_empty() {
        found.remove(0);
    }
    Ok(found)
}

/// What the worktrees are compared with: the remote's default branch as last
/// fetched, else what the repository's own folder has checked out.
struct Trunk {
    name: String,
    reference: String,
}

async fn default_branch(root: &Path, checkouts: &[Checkout]) -> Result<Option<Trunk>> {
    if let Some(remote) = freshness::remote_for(root, None).await?
        && let Some(name) = freshness::default_of(root, &remote).await?
    {
        return Ok(Some(Trunk {
            reference: tracking(&remote, &name),
            name,
        }));
    }
    let own = checkouts.iter().find(|c| c.main);
    Ok(own.and_then(|c| c.branch.clone()).map(|name| Trunk {
        reference: format!("refs/heads/{name}"),
        name,
    }))
}

/// Commits of `revision` that no remote has. None without a remote.
async fn unpushed(root: &Path, revision: &str) -> Result<Option<u64>> {
    if freshness::remotes(root).await?.is_empty() {
        return Ok(None);
    }
    let argv = ["rev-list", "--count", revision, "--not", "--remotes", "--"];
    Ok(read(root, &argv).await?.and_then(|n| n.parse().ok()))
}

/// What the commits of `revision`, in `root`, still are to somebody:
/// `ahead` of the default branch, `unpushed`, and `merged` when that branch
/// has them all and there were any (a new worktree has none).
async fn standing(
    root: &Path,
    revision: &str,
    branch: Option<&str>,
    default: Option<&Trunk>,
) -> Result<Value> {
    let default = default.filter(|d| branch != Some(d.name.as_str()));
    let ahead = match default {
        Some(default) => apart(root, revision, &default.reference)
            .await?
            .map(|(ahead, _)| ahead),
        None => None,
    };
    let moved = match branch {
        Some(branch) if ahead == Some(0) => {
            let start = config_value(
                root,
                &format!("branch.{branch}.{}", branch_review::START_KEY),
            )
            .await?;
            match start {
                Some(start) => commit_of(root, revision).await?.as_ref() != Some(&start),
                None => commit_of(root, &format!("refs/heads/{branch}@{{1}}"))
                    .await?
                    .is_some(),
            }
        }
        _ => false,
    };
    Ok(json!({
        "ahead": ahead,
        "unpushed": unpushed(root, revision).await?,
        "merged": moved,
        "default": default.map(|d| d.name.as_str()),
    }))
}

/// One worktree as `worktrees.list` and `worktrees.check` say it.
async fn look(at: &Checkout, default: Option<&Trunk>) -> Result<Value> {
    let mut row = json!({"path": at.path, "branch": at.branch, "main": at.main,
        "exists": at.path.is_dir()});
    if !at.path.is_dir() {
        return Ok(row);
    }
    // Said here, not left to `status.showUntrackedFiles`: new files count.
    let argv = args(&["status", "--porcelain", "-z", "--untracked-files=all"]);
    let status = run(&at.path, &argv).await?;
    if !status.ok {
        return Err(read_error(&status, "git status failed"));
    }
    row["changes"] = json!(porcelain(&status.stdout).len());
    if commit_of(&at.path, "HEAD").await?.is_some() {
        let standing = standing(&at.path, "HEAD", at.branch.as_deref(), default).await?;
        for (key, value) in standing.as_object().into_iter().flatten() {
            row[key] = value.clone();
        }
    }
    Ok(row)
}

/// `worktrees.list { cwd }`.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct List {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
}

/// `worktrees.list`: the worktrees of the repository `cwd` is in, its own
/// folder first, and `branches`: the ones made for a worktree that is gone,
/// with commits the default branch lacks. A worktree that cannot be read
/// says why (`error`) and costs only its own row.
pub(super) async fn list(params: List) -> Result<Value> {
    use futures_util::StreamExt;
    let (_, root) = repository(&params.cwd).await?;
    let mut all = every(&root).await?;
    let default = default_branch(&root, &all).await?;
    let used: Vec<String> = all.iter().filter_map(|c| c.branch.clone()).collect();
    let more = all.len().saturating_sub(WORKTREES_MAX);
    all.truncate(WORKTREES_MAX);
    let looks: Vec<_> = all
        .iter()
        .map(|at| {
            let default = default.as_ref();
            Box::pin(async move {
                look(at, default).await.unwrap_or_else(|error| {
                    json!({"path": at.path, "branch": at.branch, "main": at.main,
                        "exists": true, "error": error.to_string()})
                })
            })
        })
        .collect();
    let rows: Vec<Value> = futures_util::stream::iter(looks)
        .buffered(AT_ONCE)
        .collect()
        .await;
    Ok(json!({
        "root": all.iter().find(|c| c.main).map_or(&root, |c| &c.path),
        "worktrees": rows,
        "more": more,
        "branches": leftovers(&root, &used, default.as_ref()).await?,
    }))
}

/// Branches a worktree was made for (they record where they started) that no
/// folder has, and whose commits the default branch lacks.
async fn leftovers(root: &Path, used: &[String], default: Option<&Trunk>) -> Result<Vec<Value>> {
    let pattern = format!(
        "^branch\\..*\\.{}$",
        branch_review::START_KEY.to_lowercase()
    );
    let made = run(
        root,
        &args(&["config", "--local", "--name-only", "--get-regexp", &pattern]),
    )
    .await?;
    let mut rows = Vec::new();
    for key in made.stdout.lines() {
        let Some(name) = key
            .strip_prefix("branch.")
            .and_then(|key| key.rsplit_once('.'))
            .map(|(name, _)| name)
        else {
            continue;
        };
        let reference = format!("refs/heads/{name}");
        if used.iter().any(|branch| branch == name) || commit_of(root, &reference).await?.is_none()
        {
            continue;
        }
        let mut row = standing(root, &reference, Some(name), default).await?;
        if row["ahead"].as_u64().is_none_or(|ahead| ahead == 0) {
            continue;
        }
        row["branch"] = json!(name);
        rows.push(row);
        if rows.len() == LEFTOVERS_MAX {
            break;
        }
    }
    Ok(rows)
}

/// `worktrees.check { cwd, project? }`.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct Check {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    /// The project the folder is a worktree of, for when it is gone.
    #[serde(deserialize_with = "lenient")]
    project: Option<ProjectPath>,
}

/// `worktrees.check`: what a session's folder still holds, as a row of
/// `worktrees.list`. For one that is gone, `exists` is false and `branch`
/// names the branch it can be made again from (`worktrees.restore`), if any.
/// Neither a folder without git nor a project that is gone is an error.
pub(super) async fn check(params: Check) -> Result<Value> {
    let path = PathBuf::from(params.cwd.as_ref().map_or("", ProjectPath::as_str));
    if !path.is_absolute() {
        bail!("cwd must be an absolute path");
    }
    if path.is_dir() {
        let Ok((_, root)) = repository(&params.cwd).await else {
            return Ok(json!({"path": path, "exists": true, "branch": null}));
        };
        let all = every(&root).await?;
        let default = default_branch(&root, &all).await?;
        let at = all.iter().find(|c| c.path == root).cloned();
        return look(
            &at.unwrap_or(Checkout {
                path: root,
                ..Default::default()
            }),
            default.as_ref(),
        )
        .await;
    }
    let gone = |project: bool, branch: Option<String>| json!({"path": path, "exists": false, "project": project, "branch": branch});
    let Ok((_, root)) = repository(&params.project).await else {
        let folder = params.project.as_ref().map(ProjectPath::as_str);
        return Ok(gone(
            folder.is_some_and(|f| !f.is_empty() && Path::new(f).is_dir()),
            None,
        ));
    };
    let branch = crate::services::workspace::worktrees::branch_of_missing(&root, &path).await?;
    Ok(gone(true, branch))
}

/// `git.updateDefault { cwd }`: bring the local default branch up to its
/// remote's, forward only. Where a folder has it checked out that is where it
/// moves, files included, as `git pull` would; with none, only the branch
/// does. Any other folder, `cwd`'s too, stays as it is.
pub(super) async fn update_default(params: Repo) -> Result<Value> {
    let (_, root) = repository(&params.cwd).await?;
    let Some(remote) = freshness::remote_for(&root, None).await? else {
        bail!("this repository has no remote to update from");
    };
    let Some(name) = freshness::default_of(&root, &remote).await? else {
        bail!("{remote} has no default branch to update from");
    };
    // What was merged a moment ago is the point.
    let missing =
        freshness::refresh(&root, &remote, &[&name], Duration::ZERO, REVIEW_TIMEOUT).await?;
    if !missing.is_empty() {
        bail!("{remote} has no branch {name} any more");
    }
    let (own, there) = (format!("refs/heads/{name}"), tracking(&remote, &name));
    let Some((ahead, behind)) = apart(&root, &own, &there).await? else {
        bail!("there is no local branch {name} to update");
    };
    let all = every(&root).await?;
    let holds = |c: &&Checkout| c.branch.as_deref() == Some(name.as_str()) && c.path.is_dir();
    let held = all.iter().find(holds).map(|c| c.path.clone());
    if ahead > 0 && behind > 0 {
        bail!(
            "{name} here has {} that {remote}/{name} lacks, so it cannot simply move forward",
            freshness::commits(ahead)
        );
    }
    if behind > 0 {
        match &held {
            Some(folder) => act(folder, args(&["merge", "--ff-only", &there])).await?,
            // Git refuses this one too unless it only moves forward.
            None => act(&root, args(&["fetch", ".", &format!("{there}:{own}")])).await?,
        };
    }
    Ok(json!({"ok":true,"branch":name,"remote":remote,"path":held,"commits":behind}))
}
