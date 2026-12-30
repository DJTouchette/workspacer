//! Project commands: the named commands the owner saved for a project
//! (`scripts.<path>` in config.yaml, `[{name, command}]`), each run in a
//! terminal of its own.
//!
//! A caller names a saved command and never sends its text. The command is
//! typed into the user's own shell, so it finds the tools their shell sets up
//! and leaves a prompt (and its output) when it ends. Asking again while it
//! runs answers the same terminal instead of starting a second server; once
//! the shell is back at its prompt the command is typed again there.
use super::*;

/// A command typed this recently counts as running: the shell may still be
/// starting, and looks to be at its prompt until it reads the command. (So
/// does one that takes longer to start, or a command run with `exec`.)
const SETTLING: Duration = Duration::from_secs(3);
/// How long to wait for a new shell to draw something before typing. Typing
/// early mostly just shows it twice, unless a startup file reads the input.
const FIRST_PROMPT: Duration = Duration::from_secs(1);

/// `terminals.run { project, name, cwd?, shell?, cols?, rows?, restart? }`:
/// run the project's saved command `name` in `cwd` (a worktree of the
/// project; the project itself when left out). `restart` ends the terminal
/// it runs in first. Answers `{ sessionId, state }`, where `state` is
/// `started` (a new terminal), `again` (typed at the prompt of the terminal
/// it ran in before) or `running` (it still runs there; nothing was typed).
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct RunCommand {
    pub project: Value,
    pub name: Value,
    pub cwd: Value,
    pub shell: Value,
    pub cols: Value,
    pub rows: Value,
    pub restart: bool,
}

/// Which saved command runs where.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    cwd: String,
    project: String,
    name: String,
}

/// One spelling per folder, for one that exists.
fn folder(path: &str) -> String {
    crate::services::platform::paths::canonicalize(std::path::Path::new(path)).map_or_else(
        |_| path.to_owned(),
        |path| path.to_string_lossy().into_owned(),
    )
}

struct Run {
    session: String,
    shell: String,
    typed: Instant,
}

/// The terminals commands run in. Held for a whole call, so two clients
/// asking at once get one terminal.
#[derive(Default)]
pub(super) struct Runs(Mutex<BTreeMap<Key, Run>>);

/// The key that clears what is typed at `shell`'s prompt. Escape is only for
/// Windows' own shells; to a readline shell there it starts a chord.
fn clear_key(shell: &str) -> &'static str {
    let name = shell.rsplit(['/', '\\']).next().unwrap_or(shell);
    let name = name.to_ascii_lowercase();
    match name.trim_end_matches(".exe") {
        "cmd" | "powershell" | "pwsh" if cfg!(windows) => "\x1b",
        _ => "\x15",
    }
}
/// Escape and a letter that arrive together read as Alt and that letter.
const AFTER_CLEAR: Duration = Duration::from_millis(100);

/// The text of the project's saved command `name`.
fn saved(config: &Value, project: &str, name: &str) -> Result<String> {
    let commands = crate::services::workspace::worktrees::project_scripts(
        config,
        std::path::Path::new(project),
    );
    let command = commands
        .iter()
        .find(|saved| saved["name"].as_str().map(str::trim) == Some(name))
        .and_then(|saved| saved["command"].as_str())
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .ok_or_else(|| anyhow!("{project} has no saved command named {name:?}"))?;
    // Typed at once, the second line would be read by the first command.
    if command.contains(['\n', '\r']) {
        bail!("{name:?} has several lines; save it as a script file and run that");
    }
    Ok(command.to_owned())
}

/// Whether `session`'s shell waits at its prompt.
async fn at_prompt(session: &str) -> bool {
    let Some(shell) = claudemon::shell_jobs::shell_pid(session) else {
        return false;
    };
    tokio::task::spawn_blocking(move || {
        claudemon::shell_jobs::at_prompt(shell).unwrap_or_else(|| !has_children(shell))
    })
    .await
    .unwrap_or(false)
}

/// Where a terminal's foreground job cannot be told: whether the shell has
/// started anything that still runs.
fn has_children(shell: u32) -> bool {
    let mut system = sysinfo::System::new();
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        sysinfo::ProcessRefreshKind::new(),
    );
    let shell = sysinfo::Pid::from_u32(shell);
    system
        .processes()
        .values()
        .any(|process| process.parent() == Some(shell) && process.thread_kind().is_none())
}

impl Terminals {
    pub async fn run(&self, params: RunCommand) -> Result<Value> {
        let project = typed(&params.project, "project")?;
        let name = typed(&params.name, "name")?.trim();
        if project.trim().is_empty() || name.is_empty() {
            bail!("terminals.run needs the project and the name of its command");
        }
        let project = normalize_cwd(project, &self.home);
        let config = self
            .sign_in
            .get()
            .ok_or_else(|| anyhow!("this hub has no saved commands (no config directory)"))?
            .config
            .get();
        let command = saved(&config, &project, name)?;
        let cwd = match typed(&params.cwd, "cwd")? {
            cwd if cwd.trim().is_empty() => project.clone(),
            cwd => normalize_cwd(cwd, &self.home),
        };
        let shell = resolve_shell(typed(&params.shell, "shell")?)?;
        let cols = dimension(&params.cols, "cols", Some(120))?;
        let rows = dimension(&params.rows, "rows", Some(32))?;
        let key = Key {
            cwd: folder(&cwd),
            project: folder(&project),
            name: name.to_owned(),
        };
        let mut runs = self.runs.0.lock().await;
        if let Some(run) = runs.get(&key)
            && self.shell_lives(&run.session).await
        {
            let session = run.session.clone();
            if params.restart {
                self.end(&session).await;
            } else if run.typed.elapsed() < SETTLING || !at_prompt(&session).await {
                return Ok(json!({"sessionId":session,"state":"running"}));
            } else {
                let shell = run.shell.clone();
                self.type_text(&session, clear_key(&shell)).await?;
                tokio::time::sleep(AFTER_CLEAR).await;
                self.type_text(&session, &format!("{command}\r")).await?;
                runs.insert(
                    key,
                    Run {
                        session: session.clone(),
                        shell,
                        typed: Instant::now(),
                    },
                );
                return Ok(json!({"sessionId":session,"state":"again"}));
            }
        }
        // As a worktree's setup commands get them.
        let env = BTreeMap::from([
            ("SOURCE".to_owned(), project),
            ("WORKTREE".to_owned(), cwd.clone()),
        ]);
        let session = self
            .spawn(vec![shell.clone()], env, &cwd, (cols, rows), false)
            .await?;
        runs.insert(
            key,
            Run {
                session: session.clone(),
                shell,
                typed: Instant::now(),
            },
        );
        self.first_output(&session).await;
        if let Err(error) = self.type_text(&session, &format!("{command}\r")).await {
            // An empty shell nobody asked for.
            self.end(&session).await;
            return Err(error);
        }
        Ok(json!({"sessionId":session,"state":"started"}))
    }

    /// The project command each terminal was started for: the project and the
    /// command's name.
    pub(crate) async fn commands(&self) -> BTreeMap<String, (String, String)> {
        let runs = self.runs.0.lock().await;
        runs.iter()
            .map(|(key, run)| {
                let command = (key.project.clone(), key.name.clone());
                (run.session.clone(), command)
            })
            .collect()
    }

    async fn shell_lives(&self, session: &str) -> bool {
        self.engine
            .request(Command::Request {
                method: "GET".into(),
                path: format!("/sessions/{session}"),
                payload: None,
            })
            .await
            .is_ok_and(|row| row["mode"] != "stopped")
    }

    async fn end(&self, session: &str) {
        // One that already ended answers an error; nothing is left to do.
        let _ = self
            .engine
            .request(Command::Request {
                method: "POST".into(),
                path: format!("/sessions/{session}/signal"),
                payload: Some(json!({"signal":"SIGKILL"})),
            })
            .await;
    }

    async fn first_output(&self, session: &str) {
        if let Ok((replay, mut output)) = self.engine.subscribe_terminal(session).await
            && replay.is_empty()
        {
            let _ = tokio::time::timeout(FIRST_PROMPT, output.recv()).await;
        }
    }

    async fn type_text(&self, session: &str, text: &str) -> Result<()> {
        self.engine
            .request(Command::Request {
                method: "POST".into(),
                path: format!("/sessions/{session}/input"),
                payload: Some(json!({"text":text,"newline":false})),
            })
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_found_by_its_name_in_its_project_only() {
        let config = json!({"scripts": {
            "/work/app": [
                {"name": "dev", "command": " npm run dev "},
                {"name": "empty", "command": "  "},
                {"name": "lines", "command": "npm ci\nnpm run dev"},
                {"name": "broken"},
            ],
            "/work/other": [{"name": "deploy", "command": "make deploy"}],
            "/work/odd": {"build": "make"},
        }});
        assert_eq!(saved(&config, "/work/app", "dev").unwrap(), "npm run dev");
        assert_eq!(saved(&config, "/work/app/", "dev").unwrap(), "npm run dev");
        for (project, name) in [
            ("/work/app", "deploy"),
            ("/work/app", "npm run dev"),
            ("/work/app", "empty"),
            ("/work/app", "broken"),
            ("/work/odd", "build"),
            ("/work", "dev"),
        ] {
            let error = saved(&config, project, name).unwrap_err().to_string();
            assert!(error.contains("no saved command"), "{project} {name}");
        }
        let error = saved(&config, "/work/app", "lines").unwrap_err();
        assert!(error.to_string().contains("several lines"), "{error}");
    }

    #[test]
    fn a_prompt_is_cleared_with_the_key_its_shell_knows() {
        for shell in ["/bin/zsh", "bash", r"C:\Program Files\Git\bin\bash.exe"] {
            assert_eq!(clear_key(shell), "\x15", "{shell}");
        }
        let own = if cfg!(windows) { "\x1b" } else { "\x15" };
        for shell in ["cmd.exe", r"C:\Windows\System32\PowerShell.exe", "pwsh"] {
            assert_eq!(clear_key(shell), own, "{shell}");
        }
    }

    #[test]
    fn a_process_with_a_child_is_seen_to_have_one() {
        let mut child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "cat" })
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        assert!(has_children(std::process::id()));
        assert!(cfg!(windows) || !has_children(child.id()));
        let _ = child.kill();
        let _ = child.wait();
    }
}
