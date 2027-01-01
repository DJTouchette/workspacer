//! Execution-host observations. Probe output stays private, bounded and never
//! becomes an authentication claim based on a credential file's mere presence.
use super::{Capabilities, Directory, Execution, PROTOCOL, Provider, RemoteAdmission};
use crate::{
    Caller,
    services::{
        launch::agent_lifecycle::Operation, launch::models, platform::paths, shell::config::Config,
        workspace::files::GIT_NO_EXEC,
    },
};
use anyhow::{Result, anyhow, bail};
use claudemon::daemon::{
    WorktreeMaintenance,
    embedded::{Command as EngineCommand, EmbeddedClient},
};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};
use workspacer_kernel::ProjectPath;
pub type Spawn =
    Arc<dyn Fn(Caller, RemoteAdmission, Value) -> Operation<'static, Value> + Send + Sync>;
pub struct Native {
    config: Arc<Config>,
    engine: EmbeddedClient,
    spawn: Spawn,
}
impl Native {
    pub fn new(config: Arc<Config>, engine: EmbeddedClient, spawn: Spawn) -> Arc<Self> {
        Arc::new(Self {
            config,
            engine,
            spawn,
        })
    }
    async fn sessions(&self) -> Result<Value> {
        self.inventory("/sessions?state_only=true").await
    }
    async fn inventory(&self, path: &str) -> Result<Value> {
        tokio::time::timeout(
            Duration::from_secs(5),
            self.engine.request(EngineCommand::Request {
                method: "GET".into(),
                path: path.into(),
                payload: None,
            }),
        )
        .await
        .map_err(|_| anyhow!("execution host session inventory timed out"))?
    }
    /// The directories the engine's pre-warmed CLIs run in. They have no
    /// row, and hold no fence once listed: a worktree one runs in is in use.
    async fn prewarmed_dirs(&self) -> Result<Vec<String>> {
        let held = tokio::time::timeout(
            Duration::from_secs(5),
            self.engine.request(EngineCommand::Request {
                method: "GET".into(),
                path: "/sessions/prewarm/held".into(),
                payload: None,
            }),
        )
        .await
        .map_err(|_| anyhow!("execution host pre-warm inventory timed out"))??;
        crate::services::workspace::worktrees::artifact_cleanup::prewarm_dirs(&held)
    }
}
pub fn login_from_output(provider: &str, bytes: &[u8], success: bool) -> Option<bool> {
    if provider == "claude" {
        let value: Value = serde_json::from_slice(bytes).ok()?;
        let logged = value["loggedIn"].as_bool()?;
        return if logged && !success {
            None
        } else {
            Some(logged)
        };
    }
    if provider == "codex" {
        let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
        if text.contains("not logged in") {
            return Some(false);
        }
        // An account is "Logged in using ...", a key "API key configured - ...".
        if success && (text.contains("logged in") || text.contains("api key configured")) {
            return Some(true);
        }
    }
    None
}
struct Output {
    success: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}
async fn capture(
    command: &mut tokio::process::Command,
    timeout: Duration,
    limit: u64,
) -> Result<Output> {
    let output = crate::services::platform::owned_process::capture_limits(
        command,
        limit as usize,
        limit as usize,
        timeout,
    )
    .await?;
    if output.stdout.len().saturating_add(output.stderr.len()) > limit as usize {
        bail!("command output exceeded limit");
    }
    Ok(Output {
        success: output.status.success(),
        stdout: output.stdout,
        stderr: output.stderr,
    })
}
async fn login(binary: &str, provider: &str) -> Option<bool> {
    if !super::asks_login(provider) {
        return None;
    }
    let args = match provider {
        "claude" => ["auth", "status"],
        "codex" => ["login", "status"],
        _ => return None,
    };
    let mut command = tokio::process::Command::new(binary);
    command.args(args);
    let output = capture(&mut command, Duration::from_secs(3), 64 * 1024)
        .await
        .ok()?;
    let mut bytes = output.stdout;
    bytes.extend(output.stderr);
    login_from_output(provider, &bytes, output.success)
}
async fn git(repo: &str, args: &[&str]) -> Result<Output> {
    git_within(repo, args, Duration::from_secs(15)).await
}
async fn git_within(repo: &str, args: &[&str], timeout: Duration) -> Result<Output> {
    let mut command = tokio::process::Command::new("git");
    command.current_dir(repo).arg("--no-replace-objects");
    for option in GIT_NO_EXEC {
        command.args(["-c", option]);
    }
    command.args(["-c", "core.hooksPath=/dev/null"]).args(args);
    capture(&mut command, timeout, 1024 * 1024).await
}
async fn git_text(repo: &str, args: &[&str]) -> Result<String> {
    let output = git(repo, args).await?;
    if !output.success {
        bail!("execution-host Git operation failed")
    };
    Ok(String::from_utf8(output.stdout)?.trim().into())
}
/// Budget for one `origin` probe: a local config read, never the network.
const REMOTE_PROBE: Duration = Duration::from_secs(3);
/// The normalized `origin` URL of a repository root, or `None` when it has
/// none, Git fails, or the probe overruns. Bounded; never an error.
pub async fn origin_remote(path: &str) -> Option<String> {
    let output = git_within(
        path,
        &["config", "--get", "remote.origin.url"],
        REMOTE_PROBE,
    )
    .await
    .ok()
    .filter(|output| output.success)?;
    super::normalize_remote(std::str::from_utf8(&output.stdout).ok()?)
}
/// Fill `remote` for every repository root (`git: true`) concurrently. A
/// directory inside a repository is not that repository's identity (it would
/// make its root ambiguous), so only roots report one.
pub async fn with_remotes(mut directories: Vec<Directory>) -> Vec<Directory> {
    let remotes = futures_util::future::join_all(directories.iter().map(|d| async move {
        if d.git {
            origin_remote(d.path.as_str()).await
        } else {
            None
        }
    }))
    .await;
    for (directory, remote) in directories.iter_mut().zip(remotes) {
        directory.remote = remote;
    }
    directories
}
/// How many folders of stopped sessions a host offers, the latest first.
const RECENT_FOLDERS: usize = 20;
/// This host's directory choices with their identities: configured projects,
/// live local session cwds and those of the latest stopped sessions (paused
/// or ended), each with `name` and `remote`.
pub async fn describe_directories(config: &Value, sessions: &Value) -> Result<Vec<Directory>> {
    Ok(with_remotes(directory_choices(config, sessions)?).await)
}
fn updated(row: &Value) -> i64 {
    row["updated_at"]
        .as_str()
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .map_or(0, |at| at.timestamp_millis())
}
fn directory_choices(config: &Value, sessions: &Value) -> Result<Vec<Directory>> {
    let rows = sessions
        .as_array()
        .ok_or_else(|| anyhow!("invalid execution-host session inventory"))?;
    type Found = BTreeMap<std::path::PathBuf, String>;
    let mut directories = Found::new();
    let insert = |directories: &mut Found, raw: &str, source: &str| {
        let Ok(path) = paths::canonicalize(Path::new(raw)) else {
            return;
        };
        if !path.is_dir() {
            return;
        }
        directories.entry(path).or_insert_with(|| source.to_owned());
    };
    // Resolve identities before deduplicating; configured project provenance
    // wins even when an active row uses another symlink/case spelling.
    if let Some(projects) = config["projects"].as_object() {
        for raw in projects.keys() {
            insert(&mut directories, raw, "project");
        }
    }
    for row in rows {
        if crate::services::sessions::snapshots::live(row)
            && row.get("hub").is_none_or(Value::is_null)
            && let Some(cwd) = row["cwd"].as_str()
        {
            insert(&mut directories, cwd, "active");
        }
    }
    // A machine nobody works on right now still has the folders it worked in.
    let mut stopped: Vec<(i64, &str)> = rows
        .iter()
        .filter(|row| {
            crate::services::sessions::roster::ended(row)
                && row.get("hub").is_none_or(Value::is_null)
        })
        .filter_map(|row| Some((updated(row), row["cwd"].as_str()?)))
        .collect();
    stopped.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let mut recent = 0;
    let mut seen = std::collections::BTreeSet::new();
    for (_, cwd) in stopped {
        if recent == RECENT_FOLDERS || !seen.insert(cwd) {
            continue;
        }
        // An agent's own worktree is not where the next one starts: its
        // repository is, and once.
        let main = crate::services::workspace::worktrees::main_checkout(Path::new(cwd));
        let before = directories.len();
        insert(
            &mut directories,
            &main.map_or(cwd.into(), |main| main.to_string_lossy().into_owned()),
            Directory::RECENT,
        );
        recent += directories.len() - before;
    }
    Ok(directories
        .into_iter()
        .map(|(path, source)| {
            let path = ProjectPath::from(path);
            Directory {
                git: path.as_path().join(".git").exists(),
                name: Directory::name_of(path.as_str()),
                remote: None,
                path,
                source,
            }
        })
        .collect())
}
impl Execution for Native {
    fn capabilities(&self) -> Operation<'_, Capabilities> {
        Box::pin(async move {
            let config = self.config.get();
            let binaries = models::check_all(&config);
            let statuses = binaries.as_array().cloned().unwrap_or_default();
            let providers =
                futures_util::future::join_all(statuses.into_iter().map(|status| async move {
                    let provider = status["provider"].as_str().unwrap_or("").to_owned();
                    let found = status["found"] == true;
                    let asked = super::asks_login(&provider);
                    let authenticated = if !found {
                        Some(false)
                    } else if let Some(binary) = status["resolvedPath"].as_str() {
                        login(binary, &provider).await
                    } else {
                        None
                    };
                    Provider {
                        provider,
                        found,
                        authenticated,
                        note: if !found {
                            "not installed on this machine"
                        } else {
                            match authenticated {
                                Some(true) => {
                                    "installed; provider login status confirmed on this host"
                                }
                                Some(false) => "installed but not logged in on this host",
                                None if !asked => {
                                    "installed; its CLI cannot be asked whether it is signed in"
                                }
                                None => "installed; this host could not confirm a usable login",
                            }
                        }
                        .into(),
                    }
                }));
            // Login probes and the directory/origin probes run side by side.
            let (providers, cwds) = futures_util::future::join(providers, self.directories()).await;
            let cwds = cwds?;
            Ok(Capabilities {
                protocol: PROTOCOL,
                exact_model: true,
                codex_access: crate::services::launch::codex_access::levels(),
                executes: true,
                follow_ups: true,
                scope: "full".into(),
                providers,
                cwds,
                unsupported_reason: None,
            })
        })
    }
    fn directories(&self) -> Operation<'_, Vec<Directory>> {
        Box::pin(async move {
            let config = self.config.get();
            // Archived ones too: a week of rest hides a session, not its folder.
            let sessions = self
                .inventory("/sessions?state_only=true&include_archived=true")
                .await?;
            describe_directories(&config, &sessions).await
        })
    }
    fn canonical_directory<'a>(&'a self, cwd: &'a str) -> Operation<'a, String> {
        Box::pin(async move {
            let path = paths::canonicalize(Path::new(cwd))?;
            if !path.is_dir() {
                bail!("execution cwd is unavailable")
            };
            Ok(path.to_string_lossy().into_owned())
        })
    }
    fn allocate<'a>(&'a self, repo: &'a str, cwd: &'a str, branch: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            if self.canonical_directory(repo).await? != repo
                || paths::canonicalize(Path::new(
                    &git_text(repo, &["rev-parse", "--show-toplevel"]).await?,
                ))? != *repo
            {
                bail!("remote worktree allocation requires the selected repository root")
            }
            if Path::new(cwd).exists() {
                bail!("remote worktree destination already exists")
            };
            std::fs::create_dir_all(
                Path::new(cwd)
                    .parent()
                    .ok_or_else(|| anyhow!("worktree parent missing"))?,
            )?;
            // As for a worktree launched here: from the default branch as it
            // is on the remote now, where the folder is on that branch.
            let start = crate::services::workspace::git::start(Path::new(repo), None).await?;
            let start = start.commit.as_deref().unwrap_or("HEAD");
            if !git(repo, &["worktree", "add", "-b", branch, "--", cwd, start])
                .await?
                .success
            {
                bail!("remote isolated worktree allocation failed; no worker started")
            };
            Ok(())
        })
    }
    fn cleanup<'a>(&'a self, repo: &'a str, cwd: &'a str, branch: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            if !Path::new(cwd).exists() {
                return Ok(());
            }
            if self.canonical_directory(cwd).await? != cwd
                || self.canonical_directory(repo).await? != repo
            {
                bail!("dispatch cleanup path changed")
            }
            let own = git_text(cwd, &["rev-parse", "--absolute-git-dir"]).await?;
            let _maintenance = WorktreeMaintenance::acquire_git_dir(Path::new(&own))?;
            let sessions = self.sessions().await?;
            for session in sessions
                .as_array()
                .ok_or_else(|| anyhow!("invalid authoritative session inventory"))?
            {
                if session["mode"] == "stopped" {
                    continue;
                }
                let path = session["cwd"]
                    .as_str()
                    .ok_or_else(|| anyhow!("live session lacks cwd; cleanup refused"))?;
                if paths::canonicalize(Path::new(path))? == *cwd {
                    bail!("dispatch worktree still in use")
                }
            }
            for path in self.prewarmed_dirs().await? {
                if paths::canonicalize(Path::new(&path))?.starts_with(cwd) {
                    bail!("dispatch worktree still in use by a pre-warmed session")
                }
            }
            if !git_text(
                cwd,
                &[
                    "status",
                    "--porcelain",
                    "--ignored=matching",
                    "--untracked-files=all",
                ],
            )
            .await?
            .is_empty()
            {
                bail!("dispatch worktree contains changes; cleanup deferred")
            }
            if !git(repo, &["worktree", "remove", "--force", "--", cwd])
                .await?
                .success
            {
                bail!("dispatch worktree cleanup failed")
            }
            if !branch.is_empty() {
                let _ = git(repo, &["branch", "-d", "--", branch]).await;
            }
            Ok(())
        })
    }
    fn spawn<'a>(
        &'a self,
        caller: Caller,
        admission: RemoteAdmission,
        params: Value,
    ) -> Operation<'a, Value> {
        (self.spawn)(caller, admission, params)
    }
    fn blocked<'a>(&'a self, session: &'a str) -> Operation<'a, Option<bool>> {
        Box::pin(async move {
            let sessions = self.sessions().await?;
            let Some(row) = sessions
                .as_array()
                .and_then(|rows| rows.iter().find(|row| row["session_id"] == session))
            else {
                return Ok(None);
            };
            let state = row["ambient_state"]
                .as_str()
                .or_else(|| row["ambientState"].as_str());
            Ok(state.map(|state| matches!(state, "waiting_approval" | "waiting_input")))
        })
    }
}

#[cfg(test)]
mod readiness_tests {
    use super::*;
    use serde_json::json;
    /// A dispatch worktree a pre-warmed CLI runs in is never removed, and the
    /// pre-warm does not hold the worktree's maintenance fence meanwhile.
    #[cfg(unix)]
    #[tokio::test]
    async fn dispatch_cleanup_never_removes_a_worktree_a_prewarm_runs_in() {
        use std::os::unix::fs::PermissionsExt;
        let _engine_guard = crate::backend::ENGINE_TEST_LOCK.lock().await;
        let temp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(temp.path()).unwrap();
        let repo = dir.join("repo");
        std::fs::create_dir(&repo).unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "i",
            ],
        ] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(&repo)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let config_dir = dir.join("config");
        std::fs::create_dir(&config_dir).unwrap();
        let mut options = crate::Options::default();
        options.config_dir = Some(config_dir.clone());
        options.home_dir = Some(dir.join("home"));
        let backend = crate::backend::Backend::start(
            claudemon::daemon::ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: dir.join("state.db"),
            },
            claudemon::daemon::embedded::Options {
                usage_poll_on_boot: Some(false),
            },
            options,
        )
        .await
        .unwrap();
        let engine = backend.engine_client();
        let spawn: Spawn = Arc::new(|_, _, _| Box::pin(async { unreachable!("no spawn here") }));
        let native = Native::new(
            Arc::new(Config::open(config_dir.join("config.yaml"))),
            engine.clone(),
            spawn,
        );
        let (repo_s, cwd) = (repo.to_str().unwrap(), dir.join("wt"));
        let cwd_s = cwd.to_str().unwrap();
        native.allocate(repo_s, cwd_s, "wks/wt").await.unwrap();
        let bin = dir.join("quiet-claude");
        std::fs::write(
            &bin,
            "#!/bin/sh\ncase \"$1\" in --version) echo '2.1.300 (Claude Code)'; exit 0;; esac\nexec cat >/dev/null\n",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let prewarmed = engine
            .request(EngineCommand::Request {
                method: "POST".into(),
                path: "/sessions/prewarm".into(),
                payload: Some(json!({
                    "provider": "claude", "cwd": cwd_s, "bin": bin, "resume": "paused-1",
                    "warm": "tok", "env": {"CLAUDE_CONFIG_DIR": dir.join("claude")},
                })),
            })
            .await
            .unwrap();
        // This engine has no agent shim. Only Linux and Windows then tie the CLI
        // to the engine's life; elsewhere the pre-warm is refused, and nothing
        // runs in the worktree to keep it.
        if !cfg!(target_os = "linux") {
            assert_eq!(
                prewarmed,
                json!({"prewarmed": false, "reason": "unshimmed"})
            );
            native.cleanup(repo_s, cwd_s, "wks/wt").await.unwrap();
            assert!(!cwd.exists());
            backend.shutdown().await.unwrap();
            return;
        }
        assert_eq!(prewarmed, json!({"prewarmed": true}));
        let own = git_text(cwd_s, &["rev-parse", "--absolute-git-dir"])
            .await
            .unwrap();
        drop(
            WorktreeMaintenance::acquire_git_dir(Path::new(&own))
                .expect("a held pre-warm leaves the maintenance fence free"),
        );
        let refused = native.cleanup(repo_s, cwd_s, "wks/wt").await.unwrap_err();
        assert!(refused.to_string().contains("pre-warmed"), "{refused:#}");
        assert!(cwd.exists());
        let discarded = engine
            .request(EngineCommand::Request {
                method: "POST".into(),
                path: "/sessions/prewarm/discard".into(),
                payload: Some(json!({})),
            })
            .await
            .unwrap();
        assert_eq!(discarded, json!({"discarded": true}));
        native.cleanup(repo_s, cwd_s, "wks/wt").await.unwrap();
        assert!(!cwd.exists());
        backend.shutdown().await.unwrap();
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn actual_login_probe_uses_provider_arguments_and_bounded_output() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let binary = root.path().join("auth-fixture");
        let write = |body: &str| {
            std::fs::write(&binary, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let name = binary.to_str().unwrap();
        write("[ \"$1 $2\" = 'auth status' ] || exit 17\nprintf '%s' '{\"loggedIn\":true}'");
        assert_eq!(login(name, "claude").await, Some(true));
        write(
            "[ \"$1 $2\" = 'login status' ] || exit 17\nprintf '%s' 'Logged in using fixture' >&2",
        );
        assert_eq!(login(name, "codex").await, Some(true));
        write("printf '%s' '{\"loggedIn\":true}'\nexit 1");
        assert_eq!(login(name, "claude").await, None);
        write("printf '%s' 'Not logged in' >&2\nexit 1");
        assert_eq!(login(name, "codex").await, Some(false));
        // No actual provider, login, credentials, or network is involved.
        write(
            "printf '%s' 'Logged in'\ni=0\nwhile [ $i -lt 7000 ]; do printf '0123456789'; i=$((i + 1)); done",
        );
        assert_eq!(login(name, "codex").await, None);
        assert_eq!(login("/missing/workspacer-fixture", "claude").await, None);
        assert_eq!(login(name, "copilot").await, None);
    }
    #[test]
    fn retained_login_vectors_keep_unknown_and_negative_separate() {
        for (provider, raw, success, want) in [
            ("codex", "Not logged in", true, Some(false)),
            ("codex", "Not logged in", false, Some(false)),
            ("codex", "Logged in using ChatGPT", true, Some(true)),
            ("codex", "Logged in using ChatGPT", false, None),
            (
                "codex",
                "API key configured - sk-fake1***67890\nAuthentication is checked when you send a request.",
                true,
                Some(true),
            ),
            ("codex", "API key configured - sk-x", false, None),
            ("claude", r#"{"loggedIn":true}"#, true, Some(true)),
            ("claude", r#"{"loggedIn":true}"#, false, None),
            ("claude", r#"{"loggedIn":false}"#, true, Some(false)),
            (
                "claude",
                r#"{"oauthAccount":{"email":"stale@example.invalid"}}"#,
                true,
                None,
            ),
            ("claude", "unrecognized command", false, None),
            ("claude", "[true]", true, None),
            ("claude", r#"{"loggedIn":"true"}"#, true, None),
            ("copilot", "Logged in", true, None),
        ] {
            assert_eq!(
                login_from_output(provider, raw.as_bytes(), success),
                want,
                "{provider}: {raw}"
            );
        }
    }
    #[tokio::test]
    async fn repository_roots_advertise_their_normalized_origin() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let init = |name: &str, origin: Option<&str>| {
            let dir = root.join(name);
            std::fs::create_dir(&dir).unwrap();
            let run = |args: &[&str]| {
                assert!(
                    std::process::Command::new("git")
                        .current_dir(&dir)
                        .args(args)
                        .output()
                        .unwrap()
                        .status
                        .success()
                )
            };
            run(&["init", "-q"]);
            if let Some(origin) = origin {
                run(&["remote", "add", "origin", origin]);
            }
            dir
        };
        let app = init("app", Some("https://dj:secret@GitHub.com/DJ/app.git/"));
        init("bare-origin", None);
        std::fs::create_dir(app.join("sub")).unwrap();
        std::fs::create_dir(root.join("plain")).unwrap();
        let config = json!({"projects":{
            (app.to_str().unwrap()):{},
            (root.join("bare-origin").to_str().unwrap()):{},
            (app.join("sub").to_str().unwrap()):{},
            (root.join("plain").to_str().unwrap()):{},
        }});
        let described = describe_directories(&config, &json!([])).await.unwrap();
        let by_name = |name: &str| described.iter().find(|d| d.name == name).unwrap();
        assert_eq!(by_name("app").remote.as_deref(), Some("github.com/DJ/app"));
        assert!(by_name("app").git);
        assert_eq!(by_name("bare-origin").remote, None);
        // Inside a repository is not the repository: no identity.
        assert_eq!(by_name("sub").remote, None);
        assert_eq!(by_name("plain").remote, None);
        assert_eq!(
            origin_remote(root.join("missing").to_str().unwrap()).await,
            None
        );
        // The credential in the configured URL never leaves the host.
        assert!(
            !serde_json::to_string(&described)
                .unwrap()
                .contains("secret")
        );
    }
    /// A linked machine at rest: nothing configured, nothing running.
    #[tokio::test]
    async fn a_quiet_machine_offers_the_folders_it_worked_in() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let repo = root.join("app");
        std::fs::create_dir(&repo).unwrap();
        for args in [
            &["init", "-q"][..],
            &["remote", "add", "origin", "https://github.com/dj/app"],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "i",
            ],
            &["worktree", "add", "-q", "../tree", "-b", "wks/tree"],
        ] {
            let mut git = std::process::Command::new("git");
            assert!(
                git.current_dir(&repo)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let stopped = |cwd: &str, at: &str| json!({"cwd":root.join(cwd),"mode":"stopped","updated_at":at,"archived":true});
        let mut rows = vec![
            stopped("tree", "2026-12-02T10:00:00Z"),
            stopped("gone", "2026-12-03T10:00:00Z"),
        ];
        let described = describe_directories(&json!({}), &json!(rows))
            .await
            .unwrap();
        // The worktree's repository, and nothing that is no longer there.
        assert_eq!(described.len(), 1, "{described:?}");
        assert_eq!(described[0].path, repo.to_str().unwrap());
        assert_eq!(described[0].source, "recent");
        assert!(described[0].git);
        assert_eq!(described[0].remote.as_deref(), Some("github.com/dj/app"));
        // Only the latest of many.
        for n in 0..RECENT_FOLDERS + 5 {
            std::fs::create_dir(root.join(format!("n{n:02}"))).unwrap();
            rows.push(stopped(
                &format!("n{n:02}"),
                &format!("2026-12-10T10:{n:02}:00Z"),
            ));
        }
        let many = directory_choices(&json!({}), &json!(rows)).unwrap();
        assert_eq!(many.len(), RECENT_FOLDERS);
        assert_eq!(many[0].name, "n05");
    }
    #[test]
    fn cwd_menu_excludes_shells_and_remote_rows_and_keeps_project_precedence() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        for name in [
            "project", "active", "shell", "stopped", "archived", "remote", "bad", "ended",
        ] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        std::fs::write(root.join("project/.git"), "gitdir: fixture").unwrap();
        let config = json!({"projects":{(root.join("project").to_str().unwrap()):{},(root.join("missing").to_str().unwrap()):{}}});
        let rows = json!([
            {"cwd":root.join("project"),"mode":"input"},
            {"cwd":root.join("active"),"mode":"approval"},
            {"cwd":root.join("shell"),"mode":"unknown"},
            {"cwd":root.join("stopped"),"mode":"stopped"},
            {"cwd":root.join("archived"),"mode":"input","archived":true},
            {"cwd":root.join("remote"),"mode":"input","hub":"peer"},
            {"cwd":root.join("remote"),"mode":"stopped","hub":"peer"},
            {"cwd":root.join("project"),"mode":"stopped"},
            {"cwd":root.join("bad"),"mode":true},
            {"cwd":root.join("ended"),"status":"ended"}
        ]);
        let selected = directory_choices(&config, &rows).unwrap();
        let sources: Vec<_> = selected.iter().map(|d| (&*d.name, &*d.source)).collect();
        assert_eq!(
            sources,
            [
                ("active", "active"),
                ("ended", "recent"),
                ("project", "project"),
                ("stopped", "recent"),
            ]
        );
        assert_eq!(selected[0].path, root.join("active").to_str().unwrap());
        assert_eq!(selected[0].remote, None);
        assert!(!selected[0].git);
        assert!(selected[2].git);
        assert!(directory_choices(&config, &json!({})).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("project"), root.join("z-project-alias")).unwrap();
            let config = json!({"projects":{(root.join("z-project-alias").to_str().unwrap()):{}}});
            let selected = directory_choices(
                &config,
                &json!([{ "cwd":root.join("project"), "mode":"input"}]),
            )
            .unwrap();
            assert_eq!(selected.len(), 1);
            assert_eq!(selected[0].path, root.join("project").to_str().unwrap());
            assert_eq!(selected[0].source, "project");
        }
    }
}
