//! Keeping up with the remote: `git.fetch`, how far a branch is behind the
//! default branch, and the commit a new worktree starts from.
//!
//! A fetch here only ever moves `refs/remotes/<remote>/<branch>` for the
//! branches asked for. The project folder, its branch, its index and its
//! other refs stay as they are.
use super::*;
use crate::services::workspace::pull_requests::create::check_name;
use std::{collections::HashMap, sync::Arc, time::Instant};
use workspacer_kernel::ProjectPath;

/// A launch waits for this, so a remote that is slow or gone costs little.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(10);
/// Nobody waits for Changes' own fetch.
pub(super) const REVIEW_TIMEOUT: Duration = Duration::from_secs(45);
/// How old an earlier fetch may be: for a launch, for Changes opening, and
/// for its Refresh button.
const LAUNCH_AGE: Duration = Duration::from_secs(20);
const OPEN_AGE: Duration = Duration::from_secs(120);
const REFRESH_AGE: Duration = Duration::from_secs(5);
/// A remote that did not answer is not asked again this soon, so launching
/// several agents offline waits out one timeout.
const FAILURE_AGE: Duration = Duration::from_secs(30);

/// What was last fetched from one remote of one repository. The lock is held
/// through the fetch: git refuses two writers of one ref.
#[derive(Default)]
struct Fetched {
    branches: HashMap<String, Instant>,
    failed: Option<(Instant, String)>,
}
type Remotes = HashMap<(PathBuf, String), Arc<tokio::sync::Mutex<Fetched>>>;
static REMOTES: std::sync::LazyLock<std::sync::Mutex<Remotes>> =
    std::sync::LazyLock::new(Default::default);

/// `<remote>/<branch>` as it is known here.
pub(super) fn tracking(remote: &str, branch: &str) -> String {
    format!("refs/remotes/{remote}/{branch}")
}

pub(super) async fn commit_of(root: &Path, revision: &str) -> Result<Option<String>> {
    Ok(read(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{revision}^{{commit}}"),
        ],
    )
    .await?
    .filter(|commit| !commit.is_empty()))
}

/// Commits only the first has, and commits only the second has.
pub(super) async fn apart(root: &Path, one: &str, two: &str) -> Result<Option<(u64, u64)>> {
    let range = format!("{one}...{two}");
    Ok(
        read(root, &["rev-list", "--left-right", "--count", &range, "--"])
            .await?
            .and_then(|text| {
                let (left, right) = text.split_once('\t')?;
                Some((left.trim().parse().ok()?, right.trim().parse().ok()?))
            }),
    )
}

/// The branch checked out in `root`; None when HEAD is detached.
pub(super) async fn checked_out(root: &Path) -> Result<Option<String>> {
    Ok(read(root, &["symbolic-ref", "--quiet", "HEAD"])
        .await?
        .and_then(|head| head.strip_prefix("refs/heads/").map(str::to_owned))
        .filter(|branch| !branch.is_empty()))
}

pub(super) async fn remotes(root: &Path) -> Result<Vec<String>> {
    let listed = read(root, &["remote"]).await?.unwrap_or_default();
    Ok(listed
        .lines()
        .map(str::trim)
        .filter(|name| check_name(name, "remote").is_ok())
        .map(str::to_owned)
        .collect())
}

/// The remote `branch` follows, else `origin`, else the only one.
pub(super) async fn remote_for(root: &Path, branch: Option<&str>) -> Result<Option<String>> {
    let remotes = remotes(root).await?;
    if let Some(branch) = branch
        && let Some(own) = config_value(root, &format!("branch.{branch}.remote")).await?
        && remotes.contains(&own)
    {
        return Ok(Some(own));
    }
    if remotes.iter().any(|name| name == "origin") {
        return Ok(Some("origin".into()));
    }
    Ok(match remotes.as_slice() {
        [only] => Some(only.clone()),
        _ => None,
    })
}

/// The default branch of `remote`: what its `HEAD` was when it was cloned,
/// else its `main` or `master`.
pub(super) async fn default_of(root: &Path, remote: &str) -> Result<Option<String>> {
    let head = tracking(remote, "HEAD");
    if let Some(target) = read(root, &["symbolic-ref", "--quiet", &head]).await?
        && let Some(name) = target.strip_prefix(&tracking(remote, ""))
        && check_name(name, "default branch").is_ok()
    {
        return Ok(Some(name.to_owned()));
    }
    for name in ["main", "master"] {
        if commit_of(root, &tracking(remote, name)).await?.is_some() {
            return Ok(Some(name.to_owned()));
        }
    }
    Ok(None)
}

/// Bring `<remote>/<branch>` up to date for each of `branches`, unless that
/// was done within `age`. Answers the branches the remote does not have; an
/// error says why the remote could not be asked.
pub(super) async fn refresh(
    root: &Path,
    remote: &str,
    branches: &[&str],
    age: Duration,
    timeout: Duration,
) -> Result<Vec<String>> {
    let common = PathBuf::from(super::super::worktrees::common_dir(root).await?);
    let state = {
        let mut remotes = REMOTES.lock().unwrap();
        if remotes.len() > 512 {
            remotes.retain(|_, state| Arc::strong_count(state) > 1);
        }
        remotes
            .entry((common, remote.to_owned()))
            .or_default()
            .clone()
    };
    let slow = || {
        anyhow!(
            "{remote} did not answer within {} seconds",
            timeout.as_secs()
        )
    };
    let deadline = tokio::time::Instant::now() + timeout;
    let mut state = tokio::time::timeout_at(deadline, state.lock())
        .await
        .map_err(|_| slow())?;
    let mut wanted: Vec<String> = Vec::new();
    for branch in branches {
        check_name(branch, "branch")?;
        let recent = state.branches.get(*branch);
        if recent.is_none_or(|at| at.elapsed() >= age) && !wanted.iter().any(|w| w == branch) {
            wanted.push((*branch).to_owned());
        }
    }
    if let Some((at, why)) = &state.failed
        && !wanted.is_empty()
        && at.elapsed() < age.min(FAILURE_AGE)
    {
        bail!("{why}");
    }
    let mut missing = Vec::new();
    let mut retried = false;
    while !wanted.is_empty() {
        let mut argv = args(&[
            "-c",
            "core.hooksPath=/dev/null",
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-prune",
            "--no-write-fetch-head",
            "--no-auto-maintenance",
            "--recurse-submodules=no",
            "--upload-pack=git-upload-pack",
            // Only what is named below: a remote's own refspecs may write
            // anywhere, a mirror's onto the branches checked out here.
            "--refmap=",
            "--",
            remote,
        ]);
        argv.extend(
            wanted
                .iter()
                .map(|b| format!("+refs/heads/{b}:{}", tracking(remote, b))),
        );
        // The deadline ends git itself, whatever it is waiting for.
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let output = tokio::time::timeout_at(deadline, run_remote_within(root, &argv, left))
            .await
            .map_err(|_| slow())
            .and_then(|output| {
                output.map_err(|error| match format!("{error:#}").contains("timed out") {
                    true => slow(),
                    false => error,
                })
            });
        let failed = match output {
            Ok(output) if output.ok => {
                for branch in wanted.drain(..) {
                    state.branches.insert(branch, Instant::now());
                }
                state.failed = None;
                break;
            }
            Ok(output) => {
                let gone = output.stderr.lines().find_map(|line| {
                    let name = line.split_once("couldn't find remote ref refs/heads/")?.1;
                    wanted.iter().position(|branch| branch == name.trim())
                });
                if let Some(gone) = gone {
                    missing.push(wanted.remove(gone));
                    continue;
                }
                // Somebody else is fetching the same branch.
                if !retried && output.stderr.contains("cannot lock ref") {
                    retried = true;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    continue;
                }
                anyhow!("{}", failure(&output, "git fetch failed"))
            }
            Err(error) => error,
        };
        state.failed = Some((Instant::now(), failed.to_string()));
        return Err(failed);
    }
    Ok(missing)
}

/// `git.fetch { cwd, refresh? }`.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct Fetch {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    /// The user asked for it: an earlier fetch counts for a few seconds only.
    #[serde(deserialize_with = "lenient")]
    refresh: Option<bool>,
}

/// `git.fetch`: learn where the default branch and the checked-out branch are
/// on the remote, so `git.status` counts against what is there now. Answers
/// `{ remote, error? }`: a remote that could not be reached is said, and is no
/// failure of the call.
pub(super) async fn fetch(params: Fetch) -> Result<Value> {
    let (_, root) = repository(&params.cwd).await?;
    let branch = checked_out(&root).await?;
    let Some(remote) = remote_for(&root, branch.as_deref()).await? else {
        return Ok(json!({"remote":null}));
    };
    let mut wanted = Vec::new();
    wanted.extend(default_of(&root, &remote).await?);
    // What the branch follows there, which may have another name.
    if let Some(branch) = &branch
        && config_value(&root, &format!("branch.{branch}.remote")).await? == Some(remote.clone())
        && let Some(merge) = config_value(&root, &format!("branch.{branch}.merge")).await?
        && let Some(name) = merge.strip_prefix("refs/heads/")
        && check_name(name, "upstream").is_ok()
    {
        wanted.push(name.to_owned());
    }
    let wanted: Vec<&str> = wanted.iter().map(String::as_str).collect();
    let age = match params.refresh {
        Some(true) => REFRESH_AGE,
        _ => OPEN_AGE,
    };
    let error = refresh(&root, &remote, &wanted, age, REVIEW_TIMEOUT)
        .await
        .err()
        .map(|error| error.to_string());
    Ok(json!({"remote":remote,"error":error}))
}

/// How the checked-out branch stands against the default branch, as last
/// fetched: `{ name, remote, ahead, behind }`. Null on the default branch
/// itself, and where there is none to compare with.
pub(super) async fn against_default(root: &Path, branch: Option<&str>) -> Result<Value> {
    let Some(remote) = remote_for(root, branch).await? else {
        return Ok(Value::Null);
    };
    let Some(name) = default_of(root, &remote).await? else {
        return Ok(Value::Null);
    };
    if branch == Some(name.as_str()) {
        return Ok(Value::Null);
    }
    Ok(
        match apart(root, "HEAD", &tracking(&remote, &name)).await? {
            Some((ahead, behind)) => {
                json!({"name":name,"remote":remote,"ahead":ahead,"behind":behind})
            }
            None => Value::Null,
        },
    )
}

/// Where a new worktree's branch starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Start {
    /// None only in a repository without a commit.
    pub commit: Option<String>,
    /// `origin/main`, `main`, `v1.2`; None for a commit no branch names.
    pub name: Option<String>,
    /// Why it is not what one would expect, as a sentence for the user.
    pub note: Option<String>,
}

impl Start {
    pub(crate) fn wire(&self) -> Value {
        json!({"name":self.name,"commit":self.commit,"note":self.note})
    }
}

pub(super) fn commits(count: u64) -> String {
    match count {
        1 => "1 commit".into(),
        n => format!("{n} commits"),
    }
}

/// `base` that asks for what the project folder has checked out.
pub(crate) const AS_CHECKED_OUT: &str = "HEAD";

/// The commit a worktree of `root` starts from. `base` is the user's choice:
/// a branch, `<remote>/<branch>`, a tag or a commit, or [`AS_CHECKED_OUT`].
/// Without one it is the project's own commit, except that a folder on its
/// default branch with nothing of its own on it starts from that branch as
/// it is on the remote now.
pub(crate) async fn start(root: &Path, base: Option<&str>) -> Result<Start> {
    start_within(root, base, LAUNCH_TIMEOUT).await
}

pub(super) async fn start_within(
    root: &Path,
    base: Option<&str>,
    timeout: Duration,
) -> Result<Start> {
    let base = base.map(str::trim).filter(|base| !base.is_empty());
    let branch = checked_out(root).await?;
    let here = Start {
        commit: commit_of(root, "HEAD").await?,
        name: branch.clone(),
        note: None,
    };
    match base {
        Some(AS_CHECKED_OUT) => Ok(here),
        None => {
            let (Some(branch), Some(_)) = (&branch, &here.commit) else {
                return Ok(here);
            };
            let Some(remote) = remote_for(root, Some(branch)).await? else {
                return Ok(here);
            };
            if default_of(root, &remote).await?.as_ref() != Some(branch) {
                return Ok(here);
            }
            newest(root, &remote, branch, timeout).await
        }
        Some(base) => chosen(root, base, timeout).await,
    }
}

/// The local `branch`, or the remote's when it has everything the local one
/// has.
async fn newest(root: &Path, remote: &str, branch: &str, timeout: Duration) -> Result<Start> {
    let local = commit_of(root, &format!("refs/heads/{branch}")).await?;
    let asked = refresh(root, remote, &[branch], LAUNCH_AGE, timeout).await;
    let there = tracking(remote, branch);
    let known = commit_of(root, &there).await?;
    let start = |commit: Option<String>, remotely: bool, note: Option<String>| Start {
        commit,
        name: Some(match remotely {
            true => format!("{remote}/{branch}"),
            false => branch.to_owned(),
        }),
        note,
    };
    let why = match &asked {
        Err(error) => Some(format!(
            "{remote} could not be asked for newer commits: {}",
            error
                .to_string()
                .lines()
                .next()
                .unwrap_or("no reason given")
        )),
        Ok(missing) if !missing.is_empty() => {
            Some(format!("{remote} has no branch {branch} any more"))
        }
        Ok(_) => None,
    };
    let Some(local) = local else {
        return match known {
            Some(known) => Ok(start(Some(known), true, why)),
            None => match why {
                Some(why) => bail!("{why}"),
                None => bail!("{branch} is neither on {remote} nor here"),
            },
        };
    };
    if why.is_some() {
        return Ok(start(Some(local), false, why));
    }
    let Some(known) = known else {
        return Ok(start(Some(local), false, None));
    };
    match apart(root, &local, &known).await? {
        Some((0, _)) => Ok(start(Some(known), true, None)),
        Some((ahead, _)) => Ok(start(
            Some(local),
            false,
            Some(format!(
                "{branch} here has {} that {remote}/{branch} lacks",
                commits(ahead)
            )),
        )),
        None => Ok(start(Some(local), false, None)),
    }
}

/// What the user named.
async fn chosen(root: &Path, base: &str, timeout: Duration) -> Result<Start> {
    check_name(base, "The base")?;
    let named = |commit: String, name: Option<&str>| Start {
        commit: Some(commit),
        name: name.map(str::to_owned),
        note: None,
    };
    let remotes = remotes(root).await?;
    // `origin/main`: that remote's, whatever the local branch has.
    let remote = remotes
        .iter()
        .filter_map(|remote| {
            let branch = base.strip_prefix(remote.as_str())?.strip_prefix('/')?;
            Some((remote.as_str(), branch))
        })
        .max_by_key(|(remote, _)| remote.len());
    let own = commit_of(root, &format!("refs/heads/{base}")).await?;
    if let (Some((remote, branch)), None) = (remote, &own) {
        let asked = refresh(root, remote, &[branch], LAUNCH_AGE, timeout).await;
        let known = commit_of(root, &tracking(remote, branch)).await?;
        return match (known, asked) {
            (Some(commit), Ok(missing)) if missing.is_empty() => Ok(named(commit, Some(base))),
            (Some(commit), asked) => Ok(Start {
                note: Some(match asked {
                    Ok(_) => format!("{remote} has no branch {branch} any more"),
                    Err(error) => format!(
                        "{remote} could not be asked, so this is {base} as last fetched: {}",
                        error.to_string().lines().next().unwrap_or_default()
                    ),
                }),
                ..named(commit, Some(base))
            }),
            (None, Err(error)) => bail!("{base} could not be fetched: {error}"),
            (None, Ok(_)) => bail!("there is no branch {branch} on {remote}"),
        };
    }
    let follows = remote_for(root, Some(base)).await?;
    if let Some(remote) = &follows {
        let tracked = commit_of(root, &tracking(remote, base)).await?.is_some();
        if own.is_some() && tracked {
            return newest(root, remote, base, timeout).await;
        }
    }
    if let Some(commit) = own {
        return Ok(named(commit, Some(base)));
    }
    if let Some(commit) = commit_of(root, &format!("refs/tags/{base}")).await? {
        return Ok(named(commit, Some(base)));
    }
    if base.len() >= 7
        && base.bytes().all(|b| b.is_ascii_hexdigit())
        && let Some(commit) = commit_of(root, base).await?
    {
        return Ok(named(commit, None));
    }
    // One only the remote has, perhaps not fetched yet.
    if let Some(remote) = &follows {
        match newest(root, remote, base, timeout).await {
            Ok(start) => return Ok(start),
            Err(error) => bail!("{base} is not a branch, tag or commit here ({error})"),
        }
    }
    bail!("{base} is not a branch, tag or commit here")
}

/// The most branches offered to start from.
const BRANCHES_MAX: usize = 40;

/// `worktrees.bases { cwd, base? }`.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(in crate::services::workspace) struct Bases {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    base: Option<String>,
}

/// `worktrees.bases`: where a worktree made in `cwd` now would start (with
/// `base`, as `launch.spawn {worktreeBase}` takes it), and the branches it
/// could start from instead, the one changed last first. `problem` says why
/// `base` cannot be used.
pub(in crate::services::workspace) async fn bases(params: Bases) -> Result<Value> {
    let (_, root) = repository(&params.cwd).await?;
    let (start, problem) = match start(&root, params.base.as_deref()).await {
        Ok(start) => (start.wire(), None),
        Err(error) => (Value::Null, Some(error.to_string())),
    };
    let listed = run(
        &root,
        &args(&[
            "for-each-ref",
            "--sort=-committerdate",
            "--count=400",
            "--format=%(refname)%00%(symref)",
            "refs/heads",
            "refs/remotes",
        ]),
    )
    .await?;
    if !listed.ok {
        return Err(read_error(&listed, "git for-each-ref failed"));
    }
    let mut branches: Vec<&str> = Vec::new();
    let refs: Vec<&str> = listed
        .stdout
        .lines()
        .filter_map(|line| line.split_once('\0'))
        .filter(|(_, target)| target.is_empty())
        .map(|(name, _)| name)
        .collect();
    let local = |name: &str| refs.contains(&format!("refs/heads/{name}").as_str());
    for name in &refs {
        let name = match name.strip_prefix("refs/heads/") {
            Some(name) => name,
            // One that is here too is offered once, under its own name.
            None => match name.strip_prefix("refs/remotes/") {
                Some(name) if !name.split_once('/').is_some_and(|(_, b)| local(b)) => name,
                _ => continue,
            },
        };
        if check_name(name, "branch").is_ok() {
            branches.push(name);
        }
        if branches.len() == BRANCHES_MAX {
            break;
        }
    }
    Ok(json!({
        "start": start,
        "problem": problem,
        "branch": checked_out(&root).await?,
        "branches": branches,
    }))
}
