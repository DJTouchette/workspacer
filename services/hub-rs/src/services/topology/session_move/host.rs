//! What a move needs from the hub it runs in: its sessions, its projects and
//! how it starts an agent. Tests put their own in place of [`Native`].
use super::super::remote_dispatch::{Capabilities, Directory, Execution};
use crate::{
    Handle,
    client::Client,
    services::{
        Services,
        launch::{
            agent_lifecycle::{LaunchRecord, Lifecycle, Operation, Phase},
            agent_spawn::SpawnCoordinator,
            models::resolve_spawn_binary,
            receipt::SpawnReceipt,
        },
        platform::paths,
        scheduling::work_queue::{WorkQueue, project_links::Link},
        sessions::{
            full_access::{Checks, checks},
            row::{Rows, SessionRow},
            snapshots::RowLookup,
        },
        shell::config::Config,
        workspace::worktrees::{
            Worktrees, artifact_cleanup::inactivity_reason, resolve_setup, run_setup,
        },
    },
};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use workspacer_kernel::{CodexAccess, SessionMode, methods};

/// The longest brief that is carried, in bytes.
pub const BRIEF_MAX: usize = 256 * 1024;
/// The most of the conversation that is carried along with a brief that names
/// a file with it.
const CONVERSATION_MAX: usize = 96 * 1024;
/// How long the project's setup commands may each run.
const SETUP: Duration = Duration::from_secs(300);

/// What a session is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Activity {
    /// Nothing: it waits for its user, or it is stopped.
    Idle,
    Working,
    Approval,
    Question,
}

/// What the new agent reads first.
#[derive(Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Notes {
    pub text: String,
    /// Why the session's hub wrote them itself, when another was asked to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instead: Option<String>,
}

/// Who writes what the new agent reads first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Brief {
    /// The session's own agent; its hub does when the agent cannot.
    #[default]
    Agent,
    /// A cheap model.
    Summary,
    /// The hub, without a model.
    Digest,
}

/// How the new session is started. Never says more than the source had.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Launch {
    pub provider: String,
    /// What the agent may do without asking, in its provider's own words;
    /// empty for the provider's default. Never full access.
    pub permission_mode: String,
    /// Whether the agent asks nobody.
    pub full_access: bool,
    pub label: String,
    pub model: String,
    pub model_identity: String,
    pub effort: String,
    pub context_window: Option<u64>,
    pub exact_model: bool,
    pub tools_ask: bool,
}

/// A session of this hub that can be moved.
#[derive(Clone, Debug)]
pub struct Session {
    pub activity: Activity,
    pub folder: PathBuf,
    /// Different after every turn.
    pub turn: String,
    pub launch: Launch,
    /// Commands the agent left running, which stay where they are.
    pub background_tasks: u64,
}

/// Whether the new agent got its first message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Told {
    Yes,
    /// It did not, or nobody knows.
    Unsure,
}

/// What became of a launch with an id that was fixed before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Started {
    Yes(Told),
    /// Nothing knows the id: a launch may use it.
    No,
    /// That launch certainly started nothing, and its id cannot be used again.
    Never,
}

pub trait Host: Send + Sync + 'static {
    /// The session, or why it cannot be moved.
    fn session(&self, id: &str) -> Result<Session>;
    fn brief<'a>(&'a self, id: &'a str, kind: Brief) -> Operation<'a, Notes>;
    /// This hub's projects and the agents it can run.
    fn capabilities(&self) -> Operation<'_, Capabilities>;
    fn projects(&self) -> Operation<'_, Vec<Directory>>;
    fn project_links(&self) -> Vec<Link>;
    /// Where this hub makes its worktrees.
    fn worktrees(&self) -> Result<PathBuf>;
    /// Run what the project wants run in a new worktree. The answer is why it
    /// failed, if it did.
    fn set_up<'a>(&'a self, project: &'a Path, worktree: &'a Path) -> Operation<'a, String>;
    /// Start an agent in `folder` as the new session `id`.
    fn start<'a>(
        &'a self,
        id: &'a str,
        folder: &'a Path,
        launch: &'a Launch,
        message: String,
    ) -> Operation<'a, Told>;
    /// An error when it cannot be told.
    fn started<'a>(&'a self, id: &'a str) -> Operation<'a, Started>;
    /// Whether a session is, or was a moment ago, in `folder`.
    fn in_use<'a>(&'a self, folder: &'a Path) -> Operation<'a, bool>;
}

/// The hub itself.
pub(super) struct Native {
    hub: Handle,
    rows: Rows,
    lookup: RowLookup,
    config: Arc<Config>,
    lifecycle: Arc<Lifecycle>,
    spawner: Arc<SpawnCoordinator>,
    execution: Arc<dyn Execution>,
    worktrees: Arc<Worktrees>,
    queue: Option<Arc<WorkQueue>>,
}

impl Native {
    /// `None` on a hub that runs no agents.
    pub fn new(services: &Services) -> Option<Arc<Self>> {
        Some(Arc::new(Self {
            hub: services.handle.clone(),
            rows: services.session_snapshots.clone(),
            lookup: services.local_lookup(),
            config: services.config.clone()?,
            lifecycle: services.lifecycle.clone()?,
            spawner: services.spawn_coordinator.clone()?,
            execution: services.remote_execution.clone()?,
            worktrees: services.worktrees.clone()?,
            queue: services.work_queue.clone(),
        }))
    }

    /// Whether a session `id` started has not ended.
    fn has_workers(&self, id: &str) -> bool {
        let ids: Vec<_> = self.rows.read().unwrap().keys().cloned().collect();
        ids.iter()
            .filter_map(|child| (self.lookup)(child.as_str()))
            .any(|row| {
                let row = SessionRow::new(&row);
                row.parent() == Some(id) && !row.ended()
            })
    }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("").trim()
}

fn told(receipt: &Value) -> Told {
    if SpawnReceipt::read(receipt).message_queued() {
        Told::Yes
    } else {
        Told::Unsure
    }
}

/// What `mode` lets an agent of `provider` do: the mode a launch names, which
/// never is full access, and whether it is full access. The only place that
/// knows; `None` for a mode that is not on the list.
fn access(provider: &str, mode: &str) -> Option<(&'static str, bool)> {
    if provider == "codex" {
        return CodexAccess::known(mode).map(|level| match level {
            CodexAccess::Full => (CodexAccess::Ask.as_str(), true),
            level => (level.as_str(), false),
        });
    }
    Some(match (provider, mode) {
        ("claude" | "antigravity" | "copilot", "bypassPermissions" | "yolo") => ("default", true),
        ("claude" | "antigravity" | "copilot", "" | "default" | "ask") => ("default", false),
        ("claude", "manual") => ("default", false),
        ("claude" | "antigravity", "acceptEdits") => ("acceptEdits", false),
        ("antigravity", "accept-edits") => ("acceptEdits", false),
        ("claude" | "antigravity", "plan") => ("plan", false),
        ("claude" | "antigravity", "auto") => ("auto", false),
        ("claude", "dontAsk") => ("dontAsk", false),
        _ => return None,
    })
}

fn unknown_mode(provider: &str, mode: &str) -> anyhow::Error {
    anyhow!(
        "This version of Workspacer does not know the permission mode \"{mode}\" of {provider}, so it cannot tell what the new session may do. Choose another mode for this session, or update Workspacer on both computers."
    )
}

impl Launch {
    /// Whether the mode is one a move carries, in exactly the words
    /// [`access`] has for it, and says nothing of full access.
    pub(super) fn check_access(&self) -> Result<()> {
        match access(&self.provider, &self.permission_mode) {
            Some((mode, false)) if mode == self.permission_mode => Ok(()),
            _ => Err(unknown_mode(&self.provider, &self.permission_mode)),
        }
    }
}

/// The access and the model `row` runs with now, or was launched with.
fn launch_of(row: &Value, record: &LaunchRecord) -> Result<Launch> {
    let settings = &record.metadata["settings"];
    let selection = &record.metadata["launchSelection"];
    let live = ["livePermissionMode", "permission_mode", "permissionMode"]
        .iter()
        .map(|key| text(row, key))
        .find(|mode| !mode.is_empty());
    let mode = live.unwrap_or(text(settings, "permissionMode"));
    let (permission_mode, full) =
        access(&record.provider, mode).ok_or_else(|| unknown_mode(&record.provider, mode))?;
    let sandboxed = record.provider == "codex" && CodexAccess::read(mode).is_sandboxed();
    let owned = |value: &Value, key: &str| text(value, key).to_owned();
    Ok(Launch {
        provider: record.provider.clone(),
        permission_mode: permission_mode.to_owned(),
        // `checks` counts a sandboxed level too, which is less than that.
        full_access: full || !sandboxed && checks(row) == Checks::Off,
        label: ["label", "customName", "name", "title"]
            .iter()
            .map(|key| text(row, key))
            .find(|name| !name.is_empty())
            .unwrap_or("")
            .to_owned(),
        model: owned(settings, "model"),
        model_identity: owned(selection, "modelIdentity"),
        effort: owned(selection, "effort"),
        context_window: selection["contextWindow"].as_u64(),
        exact_model: selection["exactModel"] == true,
        tools_ask: settings["toolsAsk"] == true,
    })
}

impl Host for Native {
    fn session(&self, id: &str) -> Result<Session> {
        let row = (self.lookup)(id)
            .ok_or_else(|| anyhow!("This computer has no such session. Is it still open?"))?;
        let view = SessionRow::new(&row);
        if view.is_remote() {
            bail!("This session runs on another machine. Move it from there.");
        }
        let record = self.lifecycle.record(id).ok_or_else(|| {
            anyhow!("This session was not started by Workspacer, so it cannot be moved.")
        })?;
        if record.metadata["lookout"] == true {
            bail!("The assistant's own session cannot be moved.");
        }
        if view.is_wake_target() || record.metadata["isWakeTarget"] == true {
            bail!("A Fleet Manager cannot be moved: its agents report to it here.");
        }
        if self.has_workers(id) {
            bail!(
                "Agents this session started are still running, and report to it here. Wait until they are done, or stop them."
            );
        }
        if !matches!(
            record.provider.as_str(),
            "claude" | "codex" | "antigravity" | "copilot"
        ) {
            bail!("Sessions of this agent cannot be moved: it is set up on this computer only.");
        }
        if !text(&record.metadata["settings"], "launchIntegrationId").is_empty() {
            bail!("A session that a plugin helped to start cannot be moved.");
        }
        let questions = row["pendingQuestions"].as_array();
        let activity = match view.mode() {
            SessionMode::Approval => Activity::Approval,
            SessionMode::Question => Activity::Question,
            SessionMode::Responding => Activity::Working,
            _ if !row["pendingApproval"].is_null() => Activity::Approval,
            _ if questions.is_some_and(|open| !open.is_empty()) => Activity::Question,
            SessionMode::Input | SessionMode::Stopped => Activity::Idle,
            _ => bail!("This session is not ready yet. Try again in a moment."),
        };
        Ok(Session {
            activity,
            folder: view
                .cwd()
                .map_or_else(|| record.cwd.as_path().to_owned(), PathBuf::from),
            turn: row["lastTurn"]["at"].to_string(),
            launch: launch_of(&row, &record)?,
            background_tasks: row["backgroundTasks"].as_u64().unwrap_or(0),
        })
    }

    fn brief<'a>(&'a self, id: &'a str, kind: Brief) -> Operation<'a, Notes> {
        Box::pin(async move {
            let client = Client::connect_service(&self.hub).await?;
            let stopped = (self.lookup)(id).is_none_or(|row| SessionRow::new(&row).ended());
            let first = match kind {
                Brief::Agent if !stopped => methods::LAUNCH_HANDOFF_AGENT_BRIEF,
                Brief::Agent | Brief::Digest => methods::LAUNCH_HANDOFF_BRIEF,
                Brief::Summary => methods::LAUNCH_HANDOFF_SUMMARY_BRIEF,
            };
            let mut why: Option<String> = None;
            for method in [first, methods::LAUNCH_HANDOFF_BRIEF] {
                let budget =
                    crate::protocol::provider_timeout(method, crate::protocol::CALL_BUDGET);
                let answer = client
                    .call_with_timeout(method, json!({"sessionId": id}), budget)
                    .await;
                let path = match answer {
                    Ok(answer) if answer["ok"] == true => PathBuf::from(text(&answer, "path")),
                    Ok(answer) => {
                        why = Some(text(&answer, "error").to_owned());
                        continue;
                    }
                    Err(error) => {
                        why = Some(error.to_string());
                        continue;
                    }
                };
                if method == methods::LAUNCH_HANDOFF_AGENT_BRIEF {
                    // The file is there before the agent has finished it.
                    for _ in 0..60 {
                        if self.session(id)?.activity != Activity::Working {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                }
                match read_brief(&path) {
                    Ok(brief) if !brief.trim().is_empty() => {
                        return Ok(Notes {
                            text: with_conversation(brief, &path),
                            instead: why.filter(|_| method != first),
                        });
                    }
                    Ok(_) => why = Some("it is empty".into()),
                    Err(error) => why = Some(error.to_string()),
                }
            }
            let why = why.unwrap_or_default();
            bail!("The summary for the new agent could not be written: {why}")
        })
    }

    fn capabilities(&self) -> Operation<'_, Capabilities> {
        self.execution.capabilities()
    }

    fn projects(&self) -> Operation<'_, Vec<Directory>> {
        self.execution.directories()
    }

    fn project_links(&self) -> Vec<Link> {
        self.queue
            .as_ref()
            .map(|queue| queue.project_links())
            .unwrap_or_default()
    }

    fn worktrees(&self) -> Result<PathBuf> {
        self.worktrees.root()
    }

    fn set_up<'a>(&'a self, project: &'a Path, worktree: &'a Path) -> Operation<'a, String> {
        Box::pin(async move {
            let commands = resolve_setup(&self.config.get(), &[project]);
            let done = run_setup(&commands, project, worktree, SETUP).await;
            Ok(match done.as_ref().and_then(|done| done.get("failed")) {
                Some(failed) => format!("{}: {}", text(failed, "command"), text(failed, "error")),
                None => String::new(),
            })
        })
    }

    fn start<'a>(
        &'a self,
        id: &'a str,
        folder: &'a Path,
        launch: &'a Launch,
        message: String,
    ) -> Operation<'a, Told> {
        Box::pin(async move {
            let message = if launch.provider == "copilot" {
                let bin = resolve_spawn_binary(&launch.provider, &self.config.get());
                shortened(message, argument_max(&bin, cfg!(windows)))
            } else {
                message
            };
            // Everything that could give more access is said, so that no
            // setting of this hub fills it in.
            let mut params = json!({
                "sessionId": id,
                "cwd": folder,
                "provider": launch.provider,
                "transport": "stream",
                "manager": false,
                "trackTask": false,
                "skipPermissions": launch.full_access,
                "permissionMode": match launch.provider.as_str() {
                    "claude" if launch.full_access => "bypassPermissions",
                    "codex" if launch.full_access => CodexAccess::Full.as_str(),
                    _ => &launch.permission_mode,
                },
                "message": message,
            });
            for (key, value) in [
                ("label", &launch.label),
                ("model", &launch.model),
                ("modelIdentity", &launch.model_identity),
                ("effort", &launch.effort),
            ] {
                if !value.is_empty() {
                    params[key] = json!(value);
                }
            }
            if let Some(window) = launch.context_window {
                params["contextWindow"] = json!(window);
            }
            for (key, value) in [
                ("exactModel", launch.exact_model),
                ("toolsAsk", launch.tools_ask),
            ] {
                if value {
                    params[key] = json!(true);
                }
            }
            self.spawner.spawn_sanitized(params).await.map(|r| told(&r))
        })
    }

    fn started<'a>(&'a self, id: &'a str) -> Operation<'a, Started> {
        Box::pin(async move {
            let record = self.lifecycle.record(id);
            if let Some(record) = &record {
                if let Some(receipt) = &record.receipt {
                    return Ok(Started::Yes(told(receipt)));
                }
                // It was stopped, whatever it had come to.
                if matches!(record.phase, Phase::Failed) {
                    return Ok(Started::Never);
                }
            }
            if self.lifecycle.engine_knows(id).await? {
                let failed = (self.lookup)(id).is_some_and(|row| {
                    row["neverWritten"] == true || !row["startFailed"].is_null()
                });
                return Ok(if failed {
                    Started::Never
                } else {
                    Started::Yes(Told::Unsure)
                });
            }
            match record {
                None => Ok(Started::No),
                Some(r)
                    if r.engine_attempted
                        && matches!(r.phase, Phase::Preparing | Phase::Running) =>
                {
                    bail!(
                        "It is not known yet whether the new session started. Try again in a moment."
                    )
                }
                Some(_) => Ok(Started::Never),
            }
        })
    }

    fn in_use<'a>(&'a self, folder: &'a Path) -> Operation<'a, bool> {
        Box::pin(async move {
            let folder = paths::canonicalize(folder)?;
            let state = self.lifecycle.occupants().await?;
            // No age is old enough: a stopped session can go on.
            Ok(inactivity_reason(&folder, &state, Duration::MAX).is_some())
        })
    }
}

/// The longest first message, in bytes, for an agent that gets it on its
/// command line, started as `bin`. Role instructions and the other arguments
/// have what is left of what the system takes: 128 KiB for one argument on
/// Linux, 32,767 characters for the whole line on Windows, and 8,191 for a
/// script.
fn argument_max(bin: &str, windows: bool) -> usize {
    let bin = bin.to_ascii_lowercase();
    match windows {
        false => 112 * 1024,
        true if bin.ends_with(".cmd") || bin.ends_with(".bat") => 4 * 1024,
        true => 24 * 1024,
    }
}

/// `message` in no more than `room` bytes. What goes is from its middle: the
/// notes come first, and the end of the conversation last.
fn shortened(message: String, room: usize) -> String {
    /// For the line that says so.
    const NOTE: usize = 200;
    if message.len() <= room {
        return message;
    }
    let head = message.floor_char_boundary(room / 3);
    let tail = message.ceil_char_boundary(message.len() - (room - room / 3 - NOTE));
    format!(
        "{}\n\n[Workspacer left out {} KB here, as Copilot cannot take a longer message.]\n\n{}",
        &message[..head],
        (tail - head).div_ceil(1024),
        &message[tail..]
    )
}

/// `brief`, written at `path`, with the conversation at its end instead of the
/// name of the file beside it that has it, which stays on this machine.
fn with_conversation(brief: String, path: &Path) -> String {
    const NAMED: &str = "- Full conversation: `";
    let line = brief.lines().find(|line| line.starts_with(NAMED));
    let file = line.and_then(|line| line[NAMED.len()..].split('`').next());
    let beside = |file: &&str| Path::new(file).parent() == path.parent();
    let (Some(line), Some(file)) = (line, file.filter(beside)) else {
        return brief;
    };
    let Ok(said) = std::fs::read_to_string(file) else {
        return brief.replacen(line, "- Full conversation: not on this machine.", 1);
    };
    let room = CONVERSATION_MAX.min(BRIEF_MAX.saturating_sub(brief.len() + 1024));
    let from = said.ceil_char_boundary(said.len().saturating_sub(room));
    let cut = if from > 0 {
        " Its beginning is left out."
    } else {
        ""
    };
    let here = format!(
        "- Full conversation: at the end of this brief, every message uncut.{cut} The brief shortens them."
    );
    format!("{}\n{}", brief.replacen(line, &here, 1), &said[from..])
}

fn read_brief(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(BRIEF_MAX as u64)
        .read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use workspacer_kernel::user_request::{MOVED_END, MOVED_LEAD, MOVED_NOTES, is_generated};

    #[test]
    fn a_brief_carries_the_conversation_it_names() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("said.md");
        let path = dir.path().join("brief.md");
        let with_conversation = |brief: String| with_conversation(brief, &path);
        let brief = |rest: &str| {
            let file = file.display();
            format!("# Brief\n- Full conversation: `{file}` — uncut.\n{rest}")
        };
        std::fs::write(&file, "the whole request").unwrap();
        let text = with_conversation(brief("Go on.\n"));
        assert!(text.ends_with("Go on.\n\nthe whole request"), "{text}");
        assert!(!text.contains("said.md"), "{text}");

        // As much as fits, of the end.
        std::fs::write(&file, format!("first {} last", "é".repeat(BRIEF_MAX))).unwrap();
        let text = with_conversation(brief(""));
        assert!(text.ends_with(" last") && text.len() <= BRIEF_MAX);
        assert!(text.contains("Its beginning is left out"));

        std::fs::remove_file(&file).unwrap();
        assert!(!with_conversation(brief("")).contains("said.md"));
        let elsewhere = "- Full conversation: `/etc/hostname`";
        assert_eq!(with_conversation(elsewhere.into()), elsewhere);
    }

    #[test]
    fn a_first_message_fits_on_the_command_line() {
        let said = "\u{4f60}\u{597d} ".repeat(20_000);
        let message = format!("{MOVED_LEAD}.{MOVED_NOTES}the notes\n{said}the last\n\n{MOVED_END}");
        for (bin, windows, most) in [
            ("/bin/copilot", false, 128 * 1024),
            (r"C:\bin\copilot.exe", true, 32_767),
            (r"C:\npm\copilot.CMD", true, 8_191),
        ] {
            let room = argument_max(bin, windows);
            let text = shortened(message.clone(), room);
            assert!(text.len() <= room && room <= most * 7 / 8, "{bin}");
            assert!(text.len() > room - 300, "{bin}: {}", text.len());
            assert!(text.contains("the notes\n\u{4f60}"), "{bin}");
            assert!(text.contains("KB here, as Copilot cannot take"), "{bin}");
            assert!(text.contains("the last\n\n"), "{bin}");
            assert!(is_generated(&text), "{bin}");
            assert_eq!(shortened("short".into(), room), "short");
        }
    }

    #[test]
    fn only_modes_on_the_list_are_carried() {
        let check = |provider: &str, mode: &str| {
            let launch = Launch {
                provider: provider.into(),
                permission_mode: mode.into(),
                ..Default::default()
            };
            launch.check_access().map_err(|error| error.to_string())
        };
        for (provider, modes) in [
            (
                "claude",
                &["default", "acceptEdits", "plan", "dontAsk", "auto"][..],
            ),
            ("antigravity", &["default", "acceptEdits", "plan", "auto"]),
            ("codex", &["read-only", "workspace", "ask"]),
            ("copilot", &["default"]),
        ] {
            for mode in modes {
                assert_eq!(check(provider, mode), Ok(()), "{provider} {mode}");
                for changed in [format!("{mode} "), format!(" {mode}"), mode.to_uppercase()] {
                    assert!(check(provider, &changed).is_err(), "{provider} {changed:?}");
                }
            }
            for mode in [
                "bypassPermissions",
                "bypassPermissions ",
                "yolo",
                "\u{a0}yolo",
                "",
                "new",
            ] {
                let why = check(provider, mode).unwrap_err();
                assert!(why.contains("does not know the permission mode"), "{why}");
            }
        }
        assert!(check("somebody", "default").is_err());
    }

    #[test]
    fn a_receipt_says_whether_the_first_message_got_there() {
        assert_eq!(told(&json!({"messageQueued": true})), Told::Yes);
        for receipt in [
            json!({"messageQueued": false, "messageError": "no"}),
            json!({"sessionId": "s"}),
        ] {
            assert_eq!(told(&receipt), Told::Unsure);
        }
    }
}
