//! Host-owned worktree allocation and dependency linking. Nothing in the hub
//! removes a worktree; artifact cleanup only prunes build output inside one.
use crate::services::{
    platform::atomic_json, platform::paths, shell::config::Config, workspace::files::GIT_NO_EXEC,
};
use anyhow::{Result, anyhow, bail};
use claudemon::daemon::{WorktreeAdmission, WorktreeMaintenance};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use workspacer_kernel::ProjectPath;

#[path = "worktrees/artifact_cleanup.rs"]
pub mod artifact_cleanup;
#[path = "worktrees/artifact_cleanup_scheduler.rs"]
pub mod artifact_cleanup_scheduler;
#[path = "worktrees/reuse.rs"]
pub(crate) mod reuse;

/// `branch.<name>.<this>`: made from a pull request under review.
const FOREIGN_KEY: &str = "workspacerForeign";

/// The folder of the main checkout that `folder`, inside a linked worktree,
/// is a copy of; `None` outside a linked worktree.
pub fn main_checkout(folder: &Path) -> Option<PathBuf> {
    let (worktree, git_dir) = artifact_cleanup::linked_worktree(folder).ok()??;
    // Git's own two links must agree, so a `.git` file cannot name a
    // repository this folder is not a worktree of. A submodule has none.
    // Both are in the folder the `.git` file names, so that has to be one the
    // repository keeps for its worktrees.
    let link = |name: &str| {
        let text = std::fs::read_to_string(git_dir.join(name)).ok()?;
        std::fs::canonicalize(git_dir.join(text.trim_end_matches(['\n', '\r']))).ok()
    };
    let (common, marker) = (link("commondir")?, link("gitdir")?);
    if git_dir.parent()? != common.join("worktrees")
        || marker != std::fs::canonicalize(worktree.join(".git")).ok()?
        || common.file_name()? != ".git"
    {
        return None;
    }
    let inside = paths::canonicalize(folder).ok()?;
    let main = common.parent()?.join(
        inside
            .strip_prefix(paths::canonicalize(&worktree).ok()?)
            .ok()?,
    );
    main.is_dir().then_some(main)
}

/// A session has no other place to run, so a big checkout gets its time.
const CHECKOUT_TIMEOUT: Duration = Duration::from_secs(180);

struct Output {
    ok: bool,
    /// `None` when a signal ended the process itself: a shell reports one
    /// that ended its command as a code, such as 137.
    code: Option<i32>,
    stdout: String,
    stderr: String,
}
async fn capture(command: &mut tokio::process::Command, timeout: Duration) -> Result<Output> {
    let output =
        crate::services::platform::owned_process::capture(command, 16 * 1024 * 1024, timeout)
            .await?;
    Ok(Output {
        ok: output.status.success(),
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}
async fn git(cwd: &Path, args: &[&str]) -> Result<Output> {
    git_with(cwd, &[], args, Duration::from_secs(15)).await
}
/// `git` with more `key=value` config, ahead of the ones that always hold.
async fn git_with(
    cwd: &Path,
    config: &[String],
    args: &[&str],
    timeout: Duration,
) -> Result<Output> {
    capture(&mut git_command(cwd, config, args), timeout).await
}
pub(crate) fn git_command(cwd: &Path, config: &[String], args: &[&str]) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("git");
    command.current_dir(cwd).arg("--no-replace-objects");
    for key in GIT_NO_EXEC {
        command.args(["-c", key]);
    }
    for pair in config {
        command.args(["-c", pair]);
    }
    // Allocation must not execute repository hooks during checkout.
    command.args(["-c", "core.hooksPath=/dev/null"]).args(args);
    command
}
async fn git_text(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = git(cwd, args).await?;
    if !output.ok {
        bail!("{}", output.stderr.trim());
    }
    Ok(output.stdout.trim().into())
}
pub async fn info(cwd: &Path) -> Value {
    if !cwd.is_absolute() || std::fs::read_dir(cwd).is_err() {
        return json!({"isRepo":false,"directory":"invalid"});
    }
    let (top, branch) = tokio::join!(
        git(cwd, &["rev-parse", "--show-toplevel"]),
        git_text(cwd, &["rev-parse", "--abbrev-ref", "HEAD"])
    );
    match top {
        Ok(top) if top.ok && !top.stdout.trim().is_empty() => {
            let mut branch = branch.unwrap_or_default();
            if branch == "HEAD" {
                branch = git_text(cwd, &["rev-parse", "--short", "HEAD"])
                    .await
                    .unwrap_or_default();
            }
            let mut result = json!({"isRepo":true,"directory":"accessible","gitStatus":"repo","root":top.stdout.trim()});
            if !branch.is_empty() {
                result["branch"] = json!(branch);
            }
            result
        }
        Ok(top) => {
            json!({"isRepo":false,"directory":"accessible","gitStatus":if top.stderr.to_lowercase().contains("not a git repository") {"non-git"} else {"unknown"}})
        }
        Err(_) => json!({"isRepo":false,"directory":"accessible","gitStatus":"unknown"}),
    }
}
/// The Git directory every worktree of `cwd`'s repository shares.
pub(crate) async fn common_dir(cwd: &Path) -> Result<String> {
    git_text(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await
}
async fn linked(cwd: &Path) -> Result<Option<(PathBuf, PathBuf)>> {
    let root = PathBuf::from(git_text(cwd, &["rev-parse", "--show-toplevel"]).await?);
    let marker = std::fs::symlink_metadata(root.join(".git"))?;
    if marker.is_dir() {
        return Ok(None);
    }
    if !marker.is_file() || marker.file_type().is_symlink() {
        bail!("invalid linked-worktree Git marker");
    }
    let (own, common) = tokio::try_join!(
        git_text(cwd, &["rev-parse", "--absolute-git-dir"]),
        common_dir(cwd)
    )?;
    let own = std::fs::canonicalize(own)?;
    let common = std::fs::canonicalize(common)?;
    Ok((own != common).then_some((own, common)))
}
/// The commit at a pull request's head, by where it is fetched from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestHead {
    pub url: String,
    /// A full ref name there.
    pub reference: String,
}

/// Whether `cwd` is in a worktree that holds a pull request under review:
/// somebody else's code, which nothing here may run by itself. The mark is in
/// the worktree's Git administration directory, where no commit can put one.
/// One that cannot be read counts as marked.
pub fn review_worktree(cwd: &Path) -> bool {
    let Ok(Some((_, git_dir))) = artifact_cleanup::linked_worktree(cwd) else {
        return false;
    };
    match std::fs::read(git_dir.join(artifact_cleanup::WORKTREE_ALLOCATION)) {
        Ok(bytes) => {
            serde_json::from_slice::<Value>(&bytes).map_or(true, |record| record["review"] == true)
        }
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

pub struct Reservation {
    pub cwd: PathBuf,
    _admission: WorktreeAdmission,
}
pub struct Created {
    pub result: Value,
    pub reservation: Option<Reservation>,
}
/// `worktrees.restore { cwd, path, branch }`.
#[derive(Deserialize)]
pub struct Restore {
    /// The project the worktree is of.
    pub cwd: ProjectPath,
    /// Where it was.
    pub path: ProjectPath,
    pub branch: String,
}
pub struct Worktrees {
    home: PathBuf,
    config: Arc<Config>,
    // Holds a candidate until git has registered it. Returned admission
    // reservations then fence cleanup until daemon registration.
    operations: tokio::sync::Mutex<()>,
    /// Runs between the steps of making a worktree of somebody else's code.
    #[cfg(test)]
    at: std::sync::Mutex<Option<StepHook>>,
}
#[cfg(test)]
type StepHook = Box<dyn FnMut(Step, &Path) -> Result<()> + Send>;
/// The steps of [`Worktrees::create_from`] for somebody else's code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The worktree is there, empty, on a commit with nothing in it.
    Added,
    /// Its mark is written; none of the code is there yet.
    Marked,
}
impl Worktrees {
    pub fn new(home: PathBuf, config: Arc<Config>) -> Arc<Self> {
        Arc::new(Self {
            home,
            config,
            operations: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            at: Default::default(),
        })
    }
    fn step(&self, step: Step, path: &Path) -> Result<()> {
        #[cfg(test)]
        if let Some(hook) = self.at.lock().unwrap().as_mut() {
            return hook(step, path);
        }
        let _ = (step, path);
        Ok(())
    }
    pub fn root(&self) -> Result<PathBuf> {
        let config = self.config.get();
        let value = config["agents"]["worktreeRoot"]
            .as_str()
            .unwrap_or("")
            .trim();
        paths::canonicalize(
            if value.is_empty() {
                self.home.join(".workspacer/worktrees")
            } else {
                PathBuf::from(value)
            }
            .as_path(),
        )
    }
    /// A worktree on a new branch at the commit `head` names, for reviewing
    /// it. That commit is somebody else's: no setup command, dependency link,
    /// git hook or filter runs on it, and the worktree is marked so that
    /// nothing later trusts it either (see [`review_worktree`]). The mark is
    /// there before any of that code: a crash leaves either an empty
    /// worktree or a marked one.
    pub async fn create_review(
        &self,
        repo: &Path,
        name: &str,
        head: &PullRequestHead,
    ) -> Result<Created> {
        // A ref of its own keeps the commit from being collected until the
        // new branch holds it.
        let held = format!("refs/workspacer/review/{}", uuid::Uuid::new_v4().simple());
        let created = async {
            let commit = super::git::fetch_commit(repo, &head.url, &head.reference, &held).await?;
            self.create_from(
                json!({"repoCwd":repo,"name":name}),
                Some(&commit),
                &|_, _, _| {},
            )
            .await
        }
        .await;
        if let Err(error) = git(repo, &["update-ref", "-d", &held]).await {
            tracing::warn!(%error, "a fetched pull request's temporary ref was not removed");
        }
        created
    }
    pub async fn create_reserved(&self, params: Value) -> Result<Created> {
        self.create_from(params, None, &|_, _, _| {}).await
    }
    /// [`Self::create_reserved`], naming each setup command as it starts.
    pub async fn create_reported(&self, params: Value, report: &Report<'_>) -> Result<Created> {
        self.create_from(params, None, report).await
    }
    /// `review`: check out this commit instead of the project's own.
    /// `params.base` is where the branch starts ([`super::git::start`]);
    /// `params.job` the job it is for, which may take it again ([`reuse`]).
    async fn create_from(
        &self,
        params: Value,
        review: Option<&str>,
        report: &Report<'_>,
    ) -> Result<Created> {
        let cwd = paths::canonicalize(Path::new(
            params["repoCwd"]
                .as_str()
                .ok_or_else(|| anyhow!("repoCwd is required"))?,
        ))?;
        let root = self.root()?;
        if let Some(requested) = params["rootOverride"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            && paths::canonicalize(Path::new(requested))? != root
        {
            bail!("Worktree destination must match the server configuration");
        }
        let inspected = info(&cwd).await;
        let Some(project) = inspected["root"].as_str() else {
            return Ok(Created {
                result: json!({"ok":false,"error":format!("{} is not inside a git repository",cwd.display())}),
                reservation: None,
            });
        };
        let project = std::fs::canonicalize(project)?;
        let base = params["base"].as_str().filter(|b| !b.trim().is_empty());
        // Before the lock: a remote that is slow to answer holds up only the
        // launch that asked it.
        let start = if review.is_some() || review_worktree(&project) {
            if base.is_some() {
                return Ok(Created {
                    result: json!({"ok":false,"error":"a pull request under review is the only base its worktrees can have"}),
                    reservation: None,
                });
            }
            None
        } else {
            match super::git::start(&project, base).await {
                Ok(start) => Some(start),
                Err(error) => {
                    return Ok(Created {
                        result: json!({"ok":false,"error":error.to_string()}),
                        reservation: None,
                    });
                }
            }
        };
        let operation = self.operations.lock().await;
        // The commit of somebody else's to check out, if it is one: a worktree
        // made from a review's holds the same code.
        let foreign = match review {
            Some(commit) => Some(commit.to_owned()),
            None if review_worktree(&project) => {
                Some(git_text(&project, &["rev-parse", "--verify", "HEAD^{commit}"]).await?)
            }
            None => None,
        };
        let source_lease = if let Some((own, _)) = linked(&project).await? {
            Some(WorktreeMaintenance::acquire_git_dir(&own)?)
        } else {
            None
        };
        let parent = root.join(
            project
                .file_name()
                .ok_or_else(|| anyhow!("repository has no directory name"))?,
        );
        std::fs::create_dir_all(&parent)?;
        let actual_parent = std::fs::canonicalize(&parent)?;
        let expected_parent = std::fs::canonicalize(&root)?.join(project.file_name().unwrap());
        if !paths::contained(&actual_parent, &expected_parent)
            || !paths::contained(&expected_parent, &actual_parent)
        {
            bail!("worktree destination contains a symlink");
        }
        let slug = slug(params["name"].as_str().unwrap_or(""));
        for attempt in 0..3 {
            let name = if attempt == 0 {
                slug.clone()
            } else {
                format!("{slug}-{}", &uuid::Uuid::new_v4().simple().to_string()[..4])
            };
            let destination = parent.join(&name);
            let branch = format!("wks/{name}");
            if std::fs::symlink_metadata(&destination).is_ok() {
                continue;
            }
            let path = paths::git_argument(&destination)?;
            if let Some(commit) = &foreign {
                let reservation = match self
                    .add_foreign(&project, &root, &destination, &branch, commit)
                    .await?
                {
                    Added::Ready(reservation) => reservation,
                    Added::NameTaken => continue,
                    Added::Failed(error) => {
                        return Ok(Created {
                            result: json!({"ok":false,"error":error}),
                            reservation: None,
                        });
                    }
                };
                // A review starts at its author's last commit, so comparing
                // with that would show nothing of the pull request.
                if review.is_none() {
                    record_start(&project, &branch, true).await;
                }
                let mut result = json!({"ok":true,"path":destination,"branch":branch});
                if let Some(commit) = review {
                    result["commit"] = json!(commit);
                }
                return Ok(Created {
                    result,
                    reservation: Some(reservation),
                });
            }
            // Registered first, filled after: the files of a large repository
            // take seconds, and other allocations need not wait for them.
            // A commit, never a branch's name: git would follow that branch,
            // and count and push against it.
            let mut argv = vec!["worktree", "add", "--no-checkout", "-b", &branch, &path];
            argv.extend(start.iter().filter_map(|start| start.commit.as_deref()));
            let result = git(&project, &argv).await?;
            if !result.ok {
                if result.stderr.to_lowercase().contains("already exists") {
                    continue;
                }
                return Ok(Created {
                    result: json!({"ok":false,"error":result.stderr.trim()}),
                    reservation: None,
                });
            }
            // Before the allocation lock goes: git refuses, rather than waits
            // for, a config another worktree is being recorded in.
            record_start(&project, &branch, false).await;
            let (own, reservation) = reserve(&destination).await?;
            // The path now exists and has the daemon-shared reservation. Slow
            // checkouts and setup hooks need not serialize allocations in
            // other repositories/worktrees. A linked source's lease refuses
            // rather than waits, so its allocations still take turns until
            // the files are there.
            let turn = source_lease.is_some().then_some(operation);
            // What `worktree add` runs itself for the checkout.
            let argv = ["reset", "--quiet", "--hard", "--no-recurse-submodules"];
            let failure = match git_with(&destination, &[], &argv, CHECKOUT_TIMEOUT).await {
                Ok(filled) if filled.ok => None,
                Ok(filled) => Some(filled.stderr.trim().to_owned()),
                Err(error) => Some(error.to_string()),
            };
            if let Some(mut error) = failure {
                drop(reservation);
                if let Err(left) = discard(&project, &[], &path, &branch).await {
                    tracing::warn!(%left, path, branch, "a failed worktree was not removed");
                    error = format!("{error} (and {path} could not be removed: {left})");
                }
                return Ok(Created {
                    result: json!({"ok":false,"error":error}),
                    reservation: None,
                });
            }
            drop(turn);
            let mut allocation = allocation(&destination, &root)?;
            if let Some(job) = params[reuse::JOB].as_str() {
                allocation[reuse::JOB] = json!(job);
            }
            atomic_json(
                &own.join(artifact_cleanup::WORKTREE_ALLOCATION),
                &allocation,
                true,
            )?;
            let links = link_dependencies(&project, &destination)
                .await
                .unwrap_or_default();
            allocation["dependencyLinks"] = json!(links);
            atomic_json(
                &own.join(artifact_cleanup::WORKTREE_ALLOCATION),
                &allocation,
                true,
            )?;
            let setup = run_setup_reported(
                &resolve_setup(&self.config.get(), &[&cwd, &project]),
                &project,
                &destination,
                Duration::from_secs(300),
                report,
            )
            .await;
            drop(source_lease);
            let mut result = json!({"ok":true,"path":destination,"branch":branch});
            if let Some(start) = &start {
                result["base"] = start.wire();
            }
            if let Some(setup) = setup {
                result["setup"] = setup;
            }
            return Ok(Created {
                result,
                reservation: Some(reservation),
            });
        }
        Ok(Created {
            result: json!({"ok":false,"error":"could not find a free worktree name (tried 3 candidates)"}),
            reservation: None,
        })
    }

    /// Make the worktree at `params.path` again, on the `params.branch` it
    /// had: a session whose folder was deleted continues there. Its commits
    /// are what the branch has; what was uncommitted is gone. Nothing is made
    /// unless [`branch_of_missing`] names that branch for that folder.
    pub async fn restore(&self, params: Restore) -> Result<Value> {
        let (path, branch) = (params.path.as_str(), params.branch.as_str());
        if !Path::new(path).is_absolute() || branch.is_empty() {
            bail!("worktrees.restore needs cwd, path and branch");
        }
        let destination = paths::canonicalize(Path::new(path))?;
        let cwd = paths::canonicalize(Path::new(params.cwd.as_str()))?;
        let project = paths::canonicalize(Path::new(
            &git_text(&cwd, &["rev-parse", "--show-toplevel"]).await?,
        ))?;
        let _operation = self.operations.lock().await;
        if std::fs::symlink_metadata(&destination).is_ok() {
            bail!("{path} is there already");
        }
        if branch_of_missing(&project, &destination).await?.as_deref() != Some(branch) {
            bail!("{path} was not a worktree of {branch} that can be made again");
        }
        let all = super::git::checkouts::every(&project).await?;
        if let Some(other) = all
            .iter()
            .find(|c| c.branch.as_deref() == Some(branch) && c.path != destination)
        {
            bail!("{branch} is checked out in {}", other.path.display());
        }
        let root = self.root()?;
        let registered = all.iter().any(|c| c.path == destination);
        if !registered && !paths::contained(&destination, &root) {
            bail!("{path} is outside the worktree folder {}", root.display());
        }
        let argument = paths::git_argument(&destination)?;
        let kept = reuse::kept_record(&project, &destination).await;
        // Only the record of the folder that is gone; git asks for no less
        // before it takes the path again.
        if registered {
            let gone = git(&project, &["worktree", "remove", "--force", &argument]).await?;
            if !gone.ok {
                bail!("{}", gone.stderr.trim());
            }
        }
        std::fs::create_dir_all(destination.parent().unwrap_or(&root))?;
        let argv = ["worktree", "add", "--quiet", &argument, branch];
        let added = git_with(&project, &[], &argv, CHECKOUT_TIMEOUT).await?;
        if !added.ok {
            bail!("{}", added.stderr.trim());
        }
        let (own, reservation) = reserve(&destination).await?;
        let record = own.join(artifact_cleanup::WORKTREE_ALLOCATION);
        let mut allocation = allocation(&destination, &root)?;
        allocation["dependencyLinks"] = json!(
            link_dependencies(&project, &destination)
                .await
                .unwrap_or_default()
        );
        for (key, value) in kept {
            allocation[key] = value;
        }
        if paths::contained(&destination, &root) {
            atomic_json(&record, &allocation, true)?;
        }
        let setup = run_setup(
            &resolve_setup(&self.config.get(), &[&cwd, &project]),
            &project,
            &destination,
            Duration::from_secs(300),
        )
        .await;
        drop(reservation);
        let mut result = json!({"ok":true,"path":destination,"branch":branch});
        if let Some(setup) = setup {
            result["setup"] = setup;
        }
        Ok(result)
    }

    /// A worktree at somebody else's `commit`, on the new `branch`. It starts
    /// on a commit with nothing in it and gets its mark there; only then do
    /// the files and the branch become theirs. Whatever fails leaves neither
    /// the worktree nor the branch.
    async fn add_foreign(
        &self,
        project: &Path,
        root: &Path,
        destination: &Path,
        branch: &str,
        commit: &str,
    ) -> Result<Added> {
        let guard = super::git::foreign_code_guard(project).await?;
        let start = empty_commit(project, &guard).await?;
        let path = paths::git_argument(destination)?;
        let argv = [
            "worktree",
            "add",
            "--no-checkout",
            "--no-track",
            "-b",
            branch,
            &path,
            &start,
        ];
        let failure = match git_with(project, &guard, &argv, Duration::from_secs(15)).await {
            Ok(added) if added.ok => None,
            Ok(added) if added.stderr.to_lowercase().contains("already exists") => {
                return Ok(Added::NameTaken);
            }
            Ok(added) => Some(added.stderr.trim().to_owned()),
            Err(error) => Some(error.to_string()),
        };
        if let Some(failure) = failure {
            // Git makes the branch first. It is only ours to delete where we
            // put it.
            let branch = format!("refs/heads/{branch}");
            let _ = git(project, &["update-ref", "-d", &branch, &start]).await;
            return Ok(Added::Failed(failure));
        }
        match self.fill_foreign(root, destination, commit).await {
            Ok(reservation) => Ok(Added::Ready(reservation)),
            Err(error) => {
                let mut error = error.to_string();
                if let Err(left) = discard(project, &guard, &path, branch).await {
                    tracing::warn!(%left, path, branch, "a failed worktree was not removed");
                    error = format!("{error} (and {path} could not be removed: {left})");
                }
                Ok(Added::Failed(error))
            }
        }
    }

    async fn fill_foreign(
        &self,
        root: &Path,
        destination: &Path,
        commit: &str,
    ) -> Result<Reservation> {
        self.step(Step::Added, destination)?;
        let (own, reservation) = reserve(destination).await?;
        let mut allocation = allocation(destination, root)?;
        allocation["review"] = json!(true);
        atomic_json(
            &own.join(artifact_cleanup::WORKTREE_ALLOCATION),
            &allocation,
            true,
        )?;
        // The rename too must be on disk before any of the files are.
        #[cfg(unix)]
        std::fs::File::open(&own)?.sync_all()?;
        self.step(Step::Marked, destination)?;
        // Read again here: git config can depend on the worktree.
        let guard = super::git::foreign_code_guard(destination).await?;
        let argv = ["reset", "--quiet", "--hard", commit];
        let filled = git_with(destination, &guard, &argv, CHECKOUT_TIMEOUT).await?;
        if !filled.ok {
            bail!("{}", filled.stderr.trim());
        }
        Ok(reservation)
    }
}

enum Added {
    Ready(Reservation),
    /// Something else has this name: try another.
    NameTaken,
    Failed(String),
}

/// The new worktree's own Git directory, and the reservation that keeps
/// cleanup away from it.
/// The branch the worktree of `project` at `path`, now gone, can be made
/// again from. Git still knows a folder that was only deleted; one removed
/// with `git worktree remove` is known by its name, if this hub made it. None
/// when the branch is gone too, and for a pull request under review: the mark
/// that says whose code that is went with the folder.
pub(super) async fn branch_of_missing(project: &Path, path: &Path) -> Result<Option<String>> {
    let branch_exists = async |branch: &str| -> Result<bool> {
        let reference = format!("refs/heads/{branch}");
        Ok(
            git(project, &["show-ref", "--verify", "--quiet", &reference])
                .await?
                .ok,
        )
    };
    let path = &paths::canonicalize(path)?;
    let listed = super::git::checkouts::every(project).await?;
    if let Some(known) = listed.into_iter().find(|c| c.path == *path) {
        let Some(branch) = known.branch.filter(|_| !known.main) else {
            return Ok(None);
        };
        let common = PathBuf::from(common_dir(project).await?);
        let ours = !registered_review(&common, path)?;
        return Ok((ours && branch_exists(&branch).await?).then_some(branch));
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Ok(None);
    };
    let branch = format!("wks/{name}");
    let recorded = async |key: &str| -> Result<bool> {
        let key = format!("branch.{branch}.{key}");
        Ok(git(project, &["config", "--local", "--get", &key])
            .await?
            .ok)
    };
    // A review's own branch records neither.
    let made =
        recorded(super::git::branch_review::START_KEY).await? && !recorded(FOREIGN_KEY).await?;
    Ok((made && branch_exists(&branch).await?).then_some(branch))
}

/// Whether git's record of the worktree at `path` carries the mark of a pull
/// request under review. A record that cannot be found or read counts.
fn registered_review(common: &Path, path: &Path) -> Result<bool> {
    for entry in std::fs::read_dir(common.join("worktrees"))?.flatten() {
        let own = entry.path();
        let Ok(marker) = std::fs::read_to_string(own.join("gitdir")) else {
            continue;
        };
        let marker = PathBuf::from(marker.trim());
        let of = marker.parent().and_then(|of| paths::canonicalize(of).ok());
        if of.as_deref() != Some(path) {
            continue;
        }
        return Ok(
            match std::fs::read(own.join(artifact_cleanup::WORKTREE_ALLOCATION)) {
                Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
                    .map_or(true, |record| record["review"] == true),
                Err(error) => error.kind() != std::io::ErrorKind::NotFound,
            },
        );
    }
    Ok(true)
}

/// Register `worktrees.restore`.
pub(crate) fn install(worktrees: Arc<Worktrees>, registrar: &mut crate::Registrar) {
    registrar.handler(
        workspacer_kernel::methods::WORKTREES_RESTORE,
        move |_, params: Value| {
            let worktrees = worktrees.clone();
            async move {
                worktrees
                    .restore(crate::runtime::params::parse::<Restore>(params)?)
                    .await
            }
        },
    );
}

async fn reserve(destination: &Path) -> Result<(PathBuf, Reservation)> {
    let (own, _) = linked(destination)
        .await?
        .ok_or_else(|| anyhow!("allocated path is not a linked worktree"))?;
    Ok((own, hold(destination)?))
}

/// Hold the worktree at `destination` for a launch.
fn hold(destination: &Path) -> Result<Reservation> {
    let admission = destination
        .to_str()
        .map(WorktreeAdmission::acquire)
        .transpose()?
        .flatten()
        .ok_or_else(|| anyhow!("allocated path has no admission fence"))?;
    Ok(Reservation {
        cwd: destination.to_owned(),
        _admission: admission,
    })
}

/// The record that says this hub made the worktree at `destination`.
fn allocation(destination: &Path, root: &Path) -> Result<Value> {
    let mut allocation =
        json!({"version":1,"cwd":destination,"root":root,"createdAt":crate::protocol::now()});
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(destination)?;
        allocation["dev"] = json!(meta.dev());
        allocation["ino"] = json!(meta.ino());
    }
    Ok(allocation)
}

/// Record a worktree another part of the hub made under `root`, as
/// [`Worktrees`] does its own. `git_dir`: the worktree's own Git directory.
pub(crate) fn record_allocation(git_dir: &Path, destination: &Path, root: &Path) -> Result<()> {
    atomic_json(
        &git_dir.join(artifact_cleanup::WORKTREE_ALLOCATION),
        &allocation(destination, root)?,
        true,
    )
}

/// A commit with no files and no parent.
async fn empty_commit(project: &Path, guard: &[String]) -> Result<String> {
    let run = async |args: &[&str]| -> Result<String> {
        let output = git_with(project, guard, args, Duration::from_secs(15)).await?;
        if !output.ok {
            bail!("{}", output.stderr.trim());
        }
        Ok(output.stdout.trim().to_owned())
    };
    // Its name depends on the repository's hash; stdin is empty.
    let tree = run(&["mktree"]).await?;
    run(&[
        "-c",
        "user.name=Workspacer",
        "-c",
        "user.email=workspacer@localhost",
        "commit-tree",
        &tree,
        "-m",
        "Empty start of a worktree",
    ])
    .await
}

/// Remember the commit the new `branch` starts from, which nothing else does:
/// a project can have any branch checked out. Review compares with it
/// (`git.branchChanges`). Not being able to is no reason to fail a launch.
/// `foreign` is recorded first: a start alone says the branch is this hub's
/// own (see [`branch_of_missing`]).
async fn record_start(project: &Path, branch: &str, foreign: bool) {
    let recorded = async {
        if foreign {
            let key = format!("branch.{branch}.{FOREIGN_KEY}");
            git_text(project, &["config", "--local", &key, "true"]).await?;
        }
        let reference = format!("refs/heads/{branch}^{{commit}}");
        let commit = git_text(project, &["rev-parse", "--verify", &reference]).await?;
        let key = format!("branch.{branch}.{}", super::git::branch_review::START_KEY);
        git_text(project, &["config", "--local", &key, &commit]).await
    }
    .await;
    if let Err(error) = recorded {
        tracing::warn!(%error, branch, "where a worktree's branch starts was not recorded");
    }
}

/// Remove a worktree and its branch that [`Worktrees::add_foreign`] just made.
async fn discard(project: &Path, guard: &[String], path: &str, branch: &str) -> Result<()> {
    for args in [
        &["worktree", "remove", "--force", path][..],
        &["branch", "--quiet", "-D", branch],
    ] {
        let output = git_with(project, guard, args, Duration::from_secs(60)).await?;
        if !output.ok {
            bail!("{}", output.stderr.trim());
        }
    }
    Ok(())
}

pub fn slug(name: &str) -> String {
    let mut slug = String::new();
    let mut dash = false;
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || "._-".contains(c) {
            slug.push(c);
            dash = false;
        } else if !dash {
            slug.push('-');
            dash = true;
        }
    }
    let value = slug
        .trim_matches(['-', '.'])
        .chars()
        .take(40)
        .collect::<String>();
    if value.is_empty() {
        "agent".into()
    } else {
        value
    }
}
#[derive(Clone, Debug)]
pub struct Setup {
    pub raw: String,
    pub command: Option<String>,
    pub error: Option<String>,
}
fn lookup<'a>(map: &'a Value, dir: &Path) -> Option<&'a Value> {
    let key = paths::git_argument(dir)
        .ok()?
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    if let Some(value) = map.get(&key) {
        return Some(value);
    }
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(map) = map.as_object()
        && let Some(value) = map
            .iter()
            .find(|(k, _)| {
                k.replace('\\', "/").trim_end_matches('/').to_lowercase() == key.to_lowercase()
            })
            .map(|(_, v)| v)
    {
        return Some(value);
    }
    // Existing configurations can use /var instead of /private/var on macOS,
    // DOS paths on Windows, or a user-selected symlink spelling. Do not lose
    // their setup commands after admission resolves the same real directory.
    map.as_object()?
        .iter()
        .find(|(candidate, _)| {
            crate::services::fleet::task_store::project::same_cwd(
                candidate,
                dir.to_str().unwrap_or(""),
            )
        })
        .map(|(_, value)| value)
}
/// The project's saved commands (`scripts.<path>`), `[{name, command}]`.
pub(crate) fn project_scripts<'a>(config: &'a Value, dir: &Path) -> &'a [Value] {
    lookup(&config["scripts"], dir)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}
pub fn resolve_setup(config: &Value, dirs: &[&Path]) -> Vec<Setup> {
    for dir in dirs {
        let Some(commands) = lookup(&config["projects"], dir)
            .and_then(|p| p["worktreeSetup"].as_array())
            .filter(|c| !c.is_empty())
        else {
            continue;
        };
        let scripts = project_scripts(config, dir);
        return commands
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                if let Some(reference) = raw.strip_prefix("script:").filter(|r| !r.is_empty()) {
                    let command = scripts
                        .iter()
                        .find(|s| s["name"] == reference.trim())
                        .and_then(|s| s["command"].as_str())
                        .map(str::to_owned);
                    Setup {
                        raw: raw.into(),
                        error: command.is_none().then(|| {
                            format!("no script named {:?} for this project", reference.trim())
                        }),
                        command,
                    }
                } else {
                    Setup {
                        raw: raw.into(),
                        command: Some(raw.into()),
                        error: None,
                    }
                }
            })
            .collect();
    }
    vec![]
}
/// Hears each setup command as it starts: the entry as configured, its
/// place from 1, and how many there are.
pub type Report<'a> = dyn Fn(&str, usize, usize) + Send + Sync + 'a;

pub async fn run_setup(
    commands: &[Setup],
    source: &Path,
    worktree: &Path,
    timeout: Duration,
) -> Option<Value> {
    run_setup_reported(commands, source, worktree, timeout, &|_, _, _| {}).await
}
pub async fn run_setup_reported(
    commands: &[Setup],
    source: &Path,
    worktree: &Path,
    timeout: Duration,
    report: &Report<'_>,
) -> Option<Value> {
    if commands.is_empty() {
        return None;
    }
    #[cfg(windows)]
    let (source, worktree_env) = match (paths::git_argument(source), paths::git_argument(worktree))
    {
        (Ok(source), Ok(destination)) => (source, destination),
        (Err(error), _) | (_, Err(error)) => {
            return Some(json!({
                "ran":[], "failed":{"command":commands[0].raw,"error":error.to_string()},
                "skipped":commands[1..].iter().map(|command| &command.raw).collect::<Vec<_>>()
            }));
        }
    };
    // Borrowed so every setup command in the loop below can pass them.
    #[cfg(windows)]
    let (source, worktree_env) = (source.as_str(), worktree_env.as_str());
    #[cfg(not(windows))]
    let worktree_env = worktree;
    let mut ran = Vec::new();
    for (index, entry) in commands.iter().enumerate() {
        report(&entry.raw, index + 1, commands.len());
        let mut code = None;
        let error = if let Some(command) = &entry.command {
            // Paths are environment data, not shell source. Native expansion
            // preserves quoted arguments without executing punctuation in cwd.
            #[cfg(unix)]
            let text = command.clone();
            #[cfg(windows)]
            let text = command
                .replace("${SOURCE}", "!SOURCE!")
                .replace("$SOURCE", "!SOURCE!")
                .replace("${WORKTREE}", "!WORKTREE!")
                .replace("$WORKTREE", "!WORKTREE!");
            #[cfg(unix)]
            let mut process = {
                let mut p = tokio::process::Command::new("/bin/sh");
                p.args(["-c", &text]);
                p
            };
            #[cfg(windows)]
            let mut process = {
                use std::os::windows::process::CommandExt;
                let mut p = tokio::process::Command::new("cmd.exe");
                // This is an owner-configured shell program, not a CRT argv
                // value. CRT quoting adds backslashes before its quotes, which
                // cmd.exe treats literally and breaks quoted path checks.
                p.args(["/D", "/V:ON", "/S", "/C"]);
                p.as_std_mut().raw_arg(format!("\"{text}\""));
                p
            };
            process
                .current_dir(worktree)
                .env("SOURCE", source)
                .env("WORKTREE", worktree_env);
            match capture(&mut process, timeout).await {
                Ok(out) if out.ok => None,
                Ok(out) => {
                    code = out.code;
                    Some(if out.stderr.trim().is_empty() {
                        "command failed".into()
                    } else {
                        out.stderr.trim().into()
                    })
                }
                Err(error) => Some(error.to_string()),
            }
        } else {
            Some(
                entry
                    .error
                    .clone()
                    .unwrap_or_else(|| "unresolvable entry".into()),
            )
        };
        if let Some(error) = error {
            let mut failed = json!({"command":entry.raw,"error":error});
            if let Some(code) = code {
                failed["exitCode"] = json!(code);
            }
            return Some(
                json!({"ran":ran,"failed":failed,"skipped":commands[index+1..].iter().map(|c|c.raw.clone()).collect::<Vec<_>>()}),
            );
        }
        ran.push(entry.raw.clone());
    }
    Some(json!({"ran":ran,"skipped":[]}))
}
pub async fn discover_dependencies(source: &Path) -> Result<Vec<PathBuf>> {
    let tree = git(source, &["ls-tree", "-r", "--name-only", "-z", "HEAD"]).await?;
    if !tree.ok {
        bail!("dependency discovery requires a readable Git HEAD");
    }
    let mut parents = BTreeSet::from([PathBuf::new()]);
    for file in tree.stdout.split('\0').filter(|s| !s.is_empty()) {
        if file
            .split('/')
            .any(|p| p.starts_with('.') || p == "node_modules")
        {
            continue;
        }
        let mut path = Path::new(file).parent();
        while let Some(parent) = path {
            parents.insert(parent.to_owned());
            path = parent.parent();
        }
    }
    Ok(parents
        .into_iter()
        .map(|p| p.join("node_modules"))
        .filter(|p| source.join(p).is_dir())
        .collect())
}
/// Which of `paths` git ignores in `cwd`: one `check-ignore` for all of them,
/// since a monorepo has a `node_modules` per package. When git refuses the
/// list over one path, each is asked about by itself.
async fn ignored(cwd: &Path, paths: impl Iterator<Item = &str>) -> BTreeSet<String> {
    let paths: Vec<_> = paths.collect();
    if paths.is_empty() {
        return BTreeSet::new();
    }
    let mut command = git_command(cwd, &[], &["check-ignore", "-z", "--stdin"]);
    let answer = crate::services::platform::owned_process::capture_input(
        &mut command,
        paths.join("\0").as_bytes(),
        16 * 1024 * 1024,
        1024 * 1024,
        Duration::from_secs(15),
    )
    .await;
    // Exit 1: none of them is ignored.
    if let Ok(answer) = &answer
        && matches!(answer.status.code(), Some(0 | 1))
    {
        return String::from_utf8_lossy(&answer.stdout)
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect();
    }
    let mut ignored = BTreeSet::new();
    for path in paths {
        if git(cwd, &["check-ignore", "-q", path])
            .await
            .is_ok_and(|r| r.ok)
        {
            ignored.insert(path.to_owned());
        }
    }
    ignored
}
pub async fn link_dependencies(source: &Path, destination: &Path) -> Result<Vec<PathBuf>> {
    let mut made = Vec::new();
    for relative in discover_dependencies(source).await? {
        let path = destination.join(&relative);
        if std::fs::symlink_metadata(&path).is_ok() || !path.parent().is_some_and(Path::is_dir) {
            continue;
        }
        #[cfg(unix)]
        let result = std::os::unix::fs::symlink(source.join(&relative), &path);
        #[cfg(windows)]
        let result = junction::create(source.join(&relative), &path);
        if result.is_ok() {
            made.push((relative, path));
        }
    }
    // Asked with the links in place: `node_modules/` in a .gitignore does not
    // cover a link.
    let ignored = ignored(
        destination,
        made.iter().filter_map(|(relative, _)| relative.to_str()),
    )
    .await;
    let mut linked = Vec::new();
    for (relative, path) in made {
        if relative.to_str().is_some_and(|r| ignored.contains(r)) {
            linked.push(relative);
        } else {
            #[cfg(unix)]
            let _ = std::fs::remove_file(path);
            // `junction::delete` would leave an empty folder behind. This
            // removes the junction itself, never what it points to.
            #[cfg(windows)]
            let _ = std::fs::remove_dir(path);
        }
    }
    Ok(linked)
}

#[cfg(test)]
#[path = "worktrees/foreign_tests.rs"]
mod foreign_tests;
