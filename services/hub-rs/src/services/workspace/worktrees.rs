//! Host-owned worktree allocation and dependency linking. Nothing in the hub
//! removes a worktree; artifact cleanup only prunes build output inside one.
use crate::services::{
    platform::atomic_json, platform::paths, shell::config::Config, workspace::files::GIT_NO_EXEC,
};
use anyhow::{Result, anyhow, bail};
use claudemon::daemon::{WorktreeAdmission, WorktreeMaintenance};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[path = "worktrees/artifact_cleanup.rs"]
pub mod artifact_cleanup;
#[path = "worktrees/artifact_cleanup_scheduler.rs"]
pub mod artifact_cleanup_scheduler;

struct Output {
    ok: bool,
    stdout: String,
    stderr: String,
}
async fn capture(command: &mut tokio::process::Command, timeout: Duration) -> Result<Output> {
    let output =
        crate::services::platform::owned_process::capture(command, 16 * 1024 * 1024, timeout)
            .await?;
    Ok(Output {
        ok: output.status.success(),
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
    capture(&mut command, timeout).await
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
    match git(cwd, &["rev-parse", "--show-toplevel"]).await {
        Ok(top) if top.ok && !top.stdout.trim().is_empty() => {
            let mut branch = git_text(cwd, &["rev-parse", "--abbrev-ref", "HEAD"])
                .await
                .unwrap_or_default();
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
async fn linked(cwd: &Path) -> Result<Option<(PathBuf, PathBuf)>> {
    let root = PathBuf::from(git_text(cwd, &["rev-parse", "--show-toplevel"]).await?);
    let marker = std::fs::symlink_metadata(root.join(".git"))?;
    if marker.is_dir() {
        return Ok(None);
    }
    if !marker.is_file() || marker.file_type().is_symlink() {
        bail!("invalid linked-worktree Git marker");
    }
    let own = std::fs::canonicalize(git_text(cwd, &["rev-parse", "--absolute-git-dir"]).await?)?;
    let common = std::fs::canonicalize(
        git_text(
            cwd,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .await?,
    )?;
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
pub struct Worktrees {
    home: PathBuf,
    config: Arc<Config>,
    // Holds a candidate through checkout and metadata registration. Returned
    // admission reservations then fence cleanup until daemon registration.
    operations: tokio::sync::Mutex<()>,
}
impl Worktrees {
    pub fn new(home: PathBuf, config: Arc<Config>) -> Arc<Self> {
        Arc::new(Self {
            home,
            config,
            operations: tokio::sync::Mutex::new(()),
        })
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
    /// nothing later trusts it either (see [`review_worktree`]).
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
            self.create_from(json!({"repoCwd":repo,"name":name}), Some(&commit))
                .await
        }
        .await;
        if let Err(error) = git(repo, &["update-ref", "-d", &held]).await {
            tracing::warn!(%error, "a fetched pull request's temporary ref was not removed");
        }
        created
    }
    pub async fn create_reserved(&self, params: Value) -> Result<Created> {
        self.create_from(params, None).await
    }
    /// `review`: check out this commit instead of the project's own.
    async fn create_from(&self, params: Value, review: Option<&str>) -> Result<Created> {
        let _operation = self.operations.lock().await;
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
        // A worktree made from a review's holds the same code.
        let foreign = review.is_some() || review_worktree(&project);
        let guard = if foreign {
            super::git::foreign_code_guard(&project).await?
        } else {
            Vec::new()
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
            let mut argv = vec!["worktree", "add", "-b", &branch, &path];
            if let Some(commit) = review {
                argv.insert(2, "--no-track");
                argv.push(commit);
            }
            // A review has no other place to run, so a big checkout gets
            // its time.
            let timeout = Duration::from_secs(if review.is_some() { 180 } else { 15 });
            let result = git_with(&project, &guard, &argv, timeout).await?;
            if !result.ok {
                if result.stderr.to_lowercase().contains("already exists") {
                    continue;
                }
                return Ok(Created {
                    result: json!({"ok":false,"error":result.stderr.trim()}),
                    reservation: None,
                });
            }
            let (own, _) = linked(&destination)
                .await?
                .ok_or_else(|| anyhow!("allocated path is not a linked worktree"))?;
            let admission = WorktreeAdmission::acquire(destination.to_str().unwrap())?
                .ok_or_else(|| anyhow!("allocated path has no admission fence"))?;
            let reservation = Reservation {
                cwd: destination.clone(),
                _admission: admission,
            };
            // The path now has the daemon-shared reservation. Slow setup hooks
            // need not serialize allocations in other repositories/worktrees.
            drop(_operation);
            let mut allocation = json!({"version":1,"cwd":destination,"root":root,"createdAt":crate::protocol::now()});
            if foreign {
                allocation["review"] = json!(true);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let meta = std::fs::metadata(&destination)?;
                allocation["dev"] = json!(meta.dev());
                allocation["ino"] = json!(meta.ino());
            }
            atomic_json(&own.join("workspacer-allocation.json"), &allocation, true)?;
            if foreign {
                let mut result = json!({"ok":true,"path":destination,"branch":branch});
                if let Some(commit) = review {
                    result["commit"] = json!(commit);
                }
                return Ok(Created {
                    result,
                    reservation: Some(reservation),
                });
            }
            let links = link_dependencies(&project, &destination)
                .await
                .unwrap_or_default();
            allocation["dependencyLinks"] = json!(links);
            atomic_json(&own.join("workspacer-allocation.json"), &allocation, true)?;
            let setup = run_setup(
                &resolve_setup(&self.config.get(), &[&cwd, &project]),
                &project,
                &destination,
                Duration::from_secs(300),
            )
            .await;
            drop(source_lease);
            let mut result = json!({"ok":true,"path":destination,"branch":branch});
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
pub fn resolve_setup(config: &Value, dirs: &[&Path]) -> Vec<Setup> {
    for dir in dirs {
        let Some(commands) = lookup(&config["projects"], dir)
            .and_then(|p| p["worktreeSetup"].as_array())
            .filter(|c| !c.is_empty())
        else {
            continue;
        };
        let scripts = lookup(&config["scripts"], dir).and_then(Value::as_array);
        return commands
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                if let Some(reference) = raw.strip_prefix("script:").filter(|r| !r.is_empty()) {
                    let command = scripts
                        .and_then(|scripts| scripts.iter().find(|s| s["name"] == reference.trim()))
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
pub async fn run_setup(
    commands: &[Setup],
    source: &Path,
    worktree: &Path,
    timeout: Duration,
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
                Ok(out) => Some(if out.stderr.trim().is_empty() {
                    "command failed".into()
                } else {
                    out.stderr.trim().into()
                }),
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
            return Some(
                json!({"ran":ran,"failed":{"command":entry.raw,"error":error},"skipped":commands[index+1..].iter().map(|c|c.raw.clone()).collect::<Vec<_>>()}),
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
pub async fn link_dependencies(source: &Path, destination: &Path) -> Result<Vec<PathBuf>> {
    let mut linked = Vec::new();
    for relative in discover_dependencies(source).await? {
        let path = destination.join(&relative);
        if std::fs::symlink_metadata(&path).is_ok() || !path.parent().is_some_and(Path::is_dir) {
            continue;
        }
        #[cfg(unix)]
        let result = std::os::unix::fs::symlink(source.join(&relative), &path);
        #[cfg(windows)]
        let result = junction::create(source.join(&relative), &path);
        if result.is_err() {
            continue;
        }
        if git(
            destination,
            &["check-ignore", "-q", relative.to_str().unwrap()],
        )
        .await
        .is_ok_and(|r| r.ok)
        {
            linked.push(relative);
        } else {
            #[cfg(unix)]
            let _ = std::fs::remove_file(path);
            #[cfg(windows)]
            let _ = junction::delete(path);
        }
    }
    Ok(linked)
}
