//! One worktree per recurring job, taken again where nothing is lost by it.
//!
//! A job's runs start on fresh code, not where the last run stopped, so a
//! worktree is reused by moving it to a new start. That happens only when it
//! is this job's own, nobody is in it, and every file and commit in it exists
//! somewhere else. Whatever is in doubt is left exactly as it is, and the run
//! gets a new worktree. Nothing here removes a worktree or a branch.
use super::artifact_cleanup::{CleanupState, WORKTREE_ALLOCATION, inactivity_reason};
use super::*;
use std::future::Future;

/// The allocation record's key for the job a worktree was made for.
pub(super) const JOB: &str = "job";
/// The record's key for the sessions that worked in the worktree before it was
/// moved to another run's branch.
const EARLIER: &str = "earlierSessions";
/// Most of them remembered, newest last.
const MAX_EARLIER: usize = 500;

/// What git leaves in a worktree's own directory while an operation there is
/// unfinished; its files can look clean all the same.
const UNFINISHED: &[&str] = &[
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "rebase-merge",
    "rebase-apply",
    "sequencer",
    // Submodules have commits of their own, which nothing here looks at.
    "modules",
    // `git worktree lock`: somebody asked for it to be left alone.
    "locked",
];

impl Worktrees {
    /// A worktree for a run of job `job`: one of its earlier runs' where that
    /// is safe, else a new one. `fleet` says which sessions there are; when it
    /// cannot, nothing is reused.
    pub async fn create_for_job<F, Fut>(
        &self,
        mut params: Value,
        job: &str,
        fleet: F,
        report: &Report<'_>,
    ) -> Result<Created>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<CleanupState>>,
    {
        match self.reuse(&params, job, fleet, report).await {
            Ok(Some(created)) => return Ok(created),
            Ok(None) => {}
            Err(error) => tracing::info!(%error, job, "no earlier worktree of the job was reused"),
        }
        params[JOB] = json!(job);
        self.create_reported(params, report).await
    }

    async fn reuse<F, Fut>(
        &self,
        params: &Value,
        job: &str,
        fleet: F,
        report: &Report<'_>,
    ) -> Result<Option<Created>>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<CleanupState>>,
    {
        let cwd = paths::canonicalize(Path::new(params["repoCwd"].as_str().unwrap_or("")))?;
        let root = self.root()?;
        let project =
            std::fs::canonicalize(git_text(&cwd, &["rev-parse", "--show-toplevel"]).await?)?;
        if review_worktree(&project) {
            return Ok(None);
        }
        let candidates: Vec<_> = super::super::git::checkouts::every(&project)
            .await?
            .into_iter()
            .filter(|at| !at.main && at.path != project && paths::contained(&at.path, &root))
            .filter_map(|at| {
                let (record, git_dir) = record_of(&at.path, &root, job)?;
                Some((at, record, git_dir))
            })
            .collect();
        if candidates.is_empty() {
            return Ok(None);
        }
        let base = params["base"].as_str().filter(|b| !b.trim().is_empty());
        let start = super::super::git::start(&project, base).await?;
        let Some(commit) = start.commit.clone() else {
            return Ok(None);
        };
        let slug = slug(params["name"].as_str().unwrap_or(""));
        for (at, mut record, git_dir) in candidates {
            // Held while it is looked at and moved: no session can start in
            // it, and cleanup leaves it alone.
            let Ok(lease) = WorktreeMaintenance::acquire_git_dir(&git_dir) else {
                continue;
            };
            let sessions = fleet().await?;
            if let Some(why) = inactivity_reason(&at.path, &sessions, Duration::ZERO) {
                tracing::debug!(path = %at.path.display(), why, "a job's worktree is in use");
                continue;
            }
            if let Some(why) = holds_work(&at.path, &git_dir, &commit).await? {
                tracing::debug!(path = %at.path.display(), why, "a job's worktree is kept");
                continue;
            }
            // Written first: a hub that stops in between must not leave the
            // earlier sessions free to go on in a worktree that moved.
            let file = git_dir.join(WORKTREE_ALLOCATION);
            let before = record.clone();
            remember(&mut record, &at.path, &sessions);
            atomic_json(&file, &record, true)?;
            let branch = match move_to(&project, &at, &commit, &slug).await {
                Ok(Some(branch)) => branch,
                kept => {
                    atomic_json(&file, &before, true)?;
                    kept?;
                    continue;
                }
            };
            // Git refuses, rather than waits for, a config being written.
            let turn = self.operations.lock().await;
            record_start(&project, &branch, false).await;
            drop(turn);
            let links = link_dependencies(&project, &at.path)
                .await
                .unwrap_or_default();
            let known = record["dependencyLinks"].as_array().cloned();
            let mut all = known.unwrap_or_default();
            for link in links {
                let link = json!(link);
                if !all.contains(&link) {
                    all.push(link);
                }
            }
            record["dependencyLinks"] = json!(all);
            atomic_json(&file, &record, true)?;
            // From one hold to the other with nothing awaited between them, so
            // neither cleanup nor another launch gets in.
            drop(lease);
            let reservation = hold(&at.path)?;
            let setup = run_setup_reported(
                &resolve_setup(&self.config.get(), &[&cwd, &project]),
                &project,
                &at.path,
                Duration::from_secs(300),
                report,
            )
            .await;
            let mut result = json!({"ok":true,"path":at.path,"branch":branch,
                "base":start.wire(),"reused":true});
            if let Some(setup) = setup {
                result["setup"] = setup;
            }
            return Ok(Some(Created {
                result,
                reservation: Some(reservation),
            }));
        }
        Ok(None)
    }
}

/// Note in `record` which `sessions` worked in the worktree at `path`.
fn remember(record: &mut Value, path: &Path, sessions: &CleanupState) {
    let mut earlier = record[EARLIER].as_array().cloned().unwrap_or_default();
    for session in &sessions.sessions {
        let id = &session["session_id"];
        let inside = session["cwd"]
            .as_str()
            .and_then(|cwd| paths::canonicalize(Path::new(cwd)).ok())
            .is_some_and(|cwd| cwd.starts_with(path));
        if inside && id.is_string() && !earlier.contains(id) {
            earlier.push(id.clone());
        }
    }
    let extra = earlier.len().saturating_sub(MAX_EARLIER);
    record[EARLIER] = json!(earlier.split_off(extra));
}

/// What a worktree at `path` that git still lists, though the folder is gone,
/// was: whose it is and who worked in it outlive the folder.
pub(super) async fn kept_record(project: &Path, path: &Path) -> Vec<(&'static str, Value)> {
    let ask = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let Ok(common) = git_text(project, &ask).await else {
        return vec![];
    };
    let entries = std::fs::read_dir(Path::new(&common).join("worktrees"));
    let records = entries.into_iter().flatten().flatten().filter_map(|entry| {
        let bytes = std::fs::read(entry.path().join(WORKTREE_ALLOCATION)).ok()?;
        serde_json::from_slice::<Value>(&bytes).ok()
    });
    let Some(record) = records
        .into_iter()
        .find(|record| record["cwd"] == json!(path))
    else {
        return vec![];
    };
    [JOB, EARLIER]
        .into_iter()
        .filter_map(|key| Some((key, record.get(key)?.clone())))
        .collect()
}

/// Why a launch that goes on from one of the sessions `ids` (itself, or the
/// one it forks or continues) may not start in `cwd`: a later run of a job
/// took that session's worktree and is, or was, on another branch there. Its
/// changes would land in that run's work. Ask while holding the worktree's
/// admission.
pub(crate) fn taken_over(cwd: &Path, ids: &[&str]) -> Option<String> {
    let (_, git_dir) = cwd
        .ancestors()
        .find(|at| at.join(".git").exists())
        .and_then(|top| artifact_cleanup::linked_worktree(top).ok()?)?;
    let bytes = std::fs::read(git_dir.join(WORKTREE_ALLOCATION)).ok()?;
    let record: Value = serde_json::from_slice(&bytes).ok()?;
    record[EARLIER]
        .as_array()?
        .iter()
        .any(|earlier| earlier.as_str().is_some_and(|id| ids.contains(&id)))
        .then(|| {
            "a later run of this session's job has taken its worktree, so it cannot go on there. \
             What it pushed is on its own branch: start a new session on that branch to continue"
                .to_owned()
        })
}

/// The jobs that have a worktree of `cwd`'s repository on `branch`.
pub(crate) async fn jobs_on(cwd: &Path, branch: &str) -> Vec<String> {
    let checkouts = super::super::git::checkouts::every(cwd).await;
    checkouts
        .unwrap_or_default()
        .into_iter()
        .filter(|at| !at.main && at.branch.as_deref() == Some(branch))
        .filter_map(|at| {
            let (_, git_dir) = artifact_cleanup::linked_worktree(&at.path).ok()??;
            let bytes = std::fs::read(git_dir.join(WORKTREE_ALLOCATION)).ok()?;
            let record: Value = serde_json::from_slice(&bytes).ok()?;
            record[JOB].as_str().map(str::to_owned)
        })
        .collect()
}

/// The record of a worktree this hub made for `job`, and its git directory;
/// `None` for any other folder, and for one replaced since.
fn record_of(path: &Path, root: &Path, job: &str) -> Option<(Value, PathBuf)> {
    let (top, git_dir) = artifact_cleanup::linked_worktree(path).ok()??;
    let bytes = std::fs::read(git_dir.join(WORKTREE_ALLOCATION)).ok()?;
    let record: Value = serde_json::from_slice(&bytes).ok()?;
    let now = allocation(path, root).ok()?;
    if record[JOB] != job || record["review"] == true {
        return None;
    }
    // Not `dev`: btrfs and macOS can number a disk anew at each boot.
    let same = ["version", "cwd", "root", "ino"]
        .iter()
        .all(|key| record[key] == now[key]);
    if top != path || !same {
        tracing::info!(path = %path.display(), job, "a job's worktree is not the one that was made");
        return None;
    }
    Some((record, git_dir))
}

/// What in the worktree at `path` would be lost, or found changed, if it went
/// on from `start`; `None` when there is nothing.
async fn holds_work(path: &Path, git_dir: &Path, start: &str) -> Result<Option<&'static str>> {
    for name in UNFINISHED {
        if std::fs::symlink_metadata(git_dir.join(name)).is_ok() {
            return Ok(Some("an operation is unfinished, or it is locked"));
        }
    }
    let status = git(
        path,
        &[
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )
    .await?;
    if !status.ok {
        bail!("{}", status.stderr.trim());
    }
    if !status.stdout.is_empty() {
        return Ok(Some("it has uncommitted changes"));
    }
    // Files git was told not to look at can be changed without a word above.
    let files = git(path, &["ls-files", "-v"]).await?;
    if !files.ok || files.stdout.lines().any(|line| !line.starts_with("H ")) {
        return Ok(Some("some of its files are hidden from git"));
    }
    let count = git_text(
        path,
        &[
            "rev-list",
            "--count",
            "HEAD",
            "--not",
            "--remotes",
            start,
            "--",
        ],
    )
    .await?;
    Ok((count != "0").then_some("it has commits that are nowhere else"))
}

/// Move the worktree `at` to `commit`, on its own branch if nothing was ever
/// committed there, else on a new one: an earlier run's branch may be a pull
/// request's. `None`, with nothing changed, when git will not.
async fn move_to(
    project: &Path,
    at: &super::super::git::checkouts::Checkout,
    commit: &str,
    slug: &str,
) -> Result<Option<String>> {
    let head = git_text(&at.path, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
    let untouched = match at.branch.as_deref().filter(|b| b.starts_with("wks/")) {
        Some(branch) => {
            let key = format!(
                "branch.{branch}.{}",
                super::super::git::branch_review::START_KEY
            );
            let start = git(project, &["config", "--local", "--get", &key]).await?;
            let upstream = format!("branch.{branch}.merge");
            let pushed = git(project, &["config", "--local", "--get", &upstream]).await?;
            (start.ok && start.stdout.trim() == head && !pushed.ok).then(|| branch.to_owned())
        }
        None => None,
    };
    let (flag, branch) = match untouched {
        Some(branch) => ("-B", branch),
        None => {
            let unique = uuid::Uuid::new_v4().simple().to_string();
            ("-b", format!("wks/{slug}-{}", &unique[..8]))
        }
    };
    // Refuses, rather than replaces, an ignored file the new start tracks.
    let argv = [
        "checkout",
        "--quiet",
        "--no-track",
        "--no-overwrite-ignore",
        "--no-recurse-submodules",
        flag,
        &branch,
        commit,
    ];
    let moved = git_with(&at.path, &[], &argv, CHECKOUT_TIMEOUT).await?;
    if !moved.ok {
        tracing::info!(path = %at.path.display(), error = moved.stderr.trim(), "a job's worktree was not moved");
        return Ok(None);
    }
    Ok(Some(branch))
}

#[cfg(test)]
#[path = "reuse_tests.rs"]
mod tests;
