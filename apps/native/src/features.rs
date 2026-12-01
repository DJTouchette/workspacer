//! Small, typed requests for the native workspace's secondary views.
use crate::kernel::{Provider, methods};
use crate::{sessions::session::Session, wire::backend::Backend};
use anyhow::{Result, bail, ensure};
use base64::Engine;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

pub const RELEASES_URL: &str = "https://github.com/DJTouchette/workspacer/releases";
pub const MAX_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;
/// Most images one message hands the provider as real image input
/// (claudemon `session::images::MAX_IMAGES`).
pub const MAX_IMAGES: usize = 8;
/// Largest image sent as real image input: 5 MiB of base64, the Claude
/// API's per-image limit (claudemon `session::images::MAX_IMAGE_BYTES`). A
/// larger attachment still goes, as a path the agent reads.
pub const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024 / 4 * 3;
/// Most image data one message sends as real images: 20 MiB of base64
/// (claudemon `session::images::MAX_INLINE_BYTES`); the rest go as paths.
pub const MAX_IMAGES_TOTAL: u64 = 20 * 1024 * 1024 / 4 * 3;

/// The owner's writes to a job from the Jobs view. Creating and editing jobs
/// is left to agents; `Save` only ever carries a listed spec with one change
/// (approved, paused or resumed).
#[derive(Clone, Debug, PartialEq)]
pub enum JobAction {
    Save(Value),
    Run(String),
    Remove(String),
}

/// The owner's writes from the Hosts view, each answered with a fresh
/// Hosts snapshot (see `Backend::hosts_snapshot`).
#[derive(Clone, Debug, PartialEq)]
pub enum HostAction {
    /// Cancel a queued item on `host` (`local` or a peer).
    Cancel { id: String, host: String },
    /// A `queue.setConfig` patch for this hub's limits.
    SetConfig(Value),
}

/// The owner's project-link writes (`projects.setLink` /
/// `projects.removeLink`), each answered with the hub's `{links}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkAction {
    /// Use `peer_path` on `peer` for the local folder `local_path`.
    Set {
        local_path: String,
        peer: String,
        peer_path: String,
    },
    Remove {
        local_path: String,
        peer: String,
    },
}

impl LinkAction {
    /// The (local folder, peer) pair the write is about.
    pub fn pair(&self) -> (&str, &str) {
        match self {
            Self::Set {
                local_path, peer, ..
            }
            | Self::Remove { local_path, peer } => (local_path, peer),
        }
    }
}

/// The owner's writes to a repository from Review. Each one runs in the
/// repository holding `cwd`; `path: None` stages or unstages everything under
/// it. There is no discard: the hub offers no way to throw changes away.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitAction {
    Stage {
        cwd: String,
        path: Option<String>,
    },
    Unstage {
        cwd: String,
        path: Option<String>,
    },
    Commit {
        cwd: String,
        message: String,
    },
    Push {
        cwd: String,
    },
    /// Fast-forward only (`git.pull`): never a merge commit.
    Pull {
        cwd: String,
    },
    /// Throw away one file's unstaged changes (`git.discard`); an untracked
    /// file is deleted. Destructive, so Review asks twice.
    Discard {
        cwd: String,
        path: String,
    },
}

impl GitAction {
    pub fn cwd(&self) -> &str {
        match self {
            Self::Stage { cwd, .. }
            | Self::Unstage { cwd, .. }
            | Self::Commit { cwd, .. }
            | Self::Push { cwd }
            | Self::Pull { cwd }
            | Self::Discard { cwd, .. } => cwd,
        }
    }
}

/// A write to a linked pull request's discussion, made as the user signed in
/// to the provider's CLI on the hub's machine. Each answers with the
/// refreshed `pr.threads`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrAction {
    Reply {
        url: String,
        thread: String,
        body: String,
    },
    Comment {
        url: String,
        body: String,
    },
    Resolve {
        url: String,
        thread: String,
        resolved: bool,
    },
}

impl PrAction {
    pub fn url(&self) -> &str {
        match self {
            Self::Reply { url, .. } | Self::Comment { url, .. } | Self::Resolve { url, .. } => url,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Request {
    /// Read-only view of a chat-linked file on the session's machine.
    FilePreview {
        session: String,
        target: crate::conversation::links::FileTarget,
    },
    /// Write an edited file back on the session's machine. Unless `force`,
    /// the hub's current contents must still equal `base` (what the editor
    /// loaded); otherwise nothing is written and the answer is a conflict.
    SaveFile {
        session: String,
        path: String,
        contents: String,
        base: String,
        force: bool,
    },
    /// One directory of a file explorer, read on the session's machine by
    /// `fs.listEntries`. `.git` is always omitted; git-ignored entries are
    /// omitted unless `include_ignored` (older hubs always omit them, and say
    /// so by not echoing `includeIgnored: true`). Entries say whether git
    /// tracks them (`tracked`) where the hub can tell.
    ListDir {
        path: String,
        include_ignored: bool,
    },
    Previews {
        paths: Vec<String>,
    },
    /// The pictures a previewed Markdown document shows, read on the
    /// session's machine by `fs.readImage` (bounded in number and size) and
    /// returned by path as PNGs no wider than the reading column needs.
    DocumentImages {
        paths: Vec<String>,
    },
    CardDiff {
        session: String,
        path: String,
    },
    TurnChanges {
        session: String,
        turn: String,
        cwd: String,
    },
    /// Session history, first page. Prefers `sessions.history` (every
    /// session the hub has ever seen, paged) and answers
    /// `{history: true, sessions, next}`; a hub without it answers the bare
    /// `sessions.recent` array instead.
    Recent,
    /// One more page of `sessions.history`: `cursor` set loads older rows for
    /// the list already shown (its own `recent-more` slot); `None` is a
    /// server-side search for `query` (the `recent-search` slot), kept apart
    /// from the unfiltered list so clearing a search costs no reload.
    HistoryPage {
        query: String,
        cursor: Option<String>,
    },
    /// Delete one stopped session from history for good
    /// (`sessions.forget`): its row, events and transcript copy. The only
    /// way anything leaves history. Never superseded while in flight.
    ForgetSession {
        session: String,
    },
    Changes {
        cwd: String,
    },
    Diff {
        cwd: String,
        path: String,
        staged: bool,
        untracked: bool,
    },
    /// The repository's recent commits (`git.log`, newest first).
    Log {
        cwd: String,
    },
    /// One commit's whole patch (`git.commitDiff`). Shares the `diff` slot,
    /// so choosing a commit replaces a working-tree diff and vice versa.
    CommitDiff {
        cwd: String,
        hash: String,
    },
    /// Stage, unstage, commit or push. Never superseded while in flight.
    Git(GitAction),
    Setup {
        provider: Provider,
        check: bool,
    },
    History {
        session: String,
    },
    SubagentHistory {
        session: crate::kernel::SessionId,
        agent: crate::kernel::AgentId,
    },
    /// One read of a background task's log (`sessions.taskOutput`): from
    /// `offset` when following, else the tail. The daemon resolves the file
    /// from the task id; no path is ever sent.
    TaskOutput {
        session: String,
        task: String,
        /// The task file, or the file its command redirects into.
        source: crate::sessions::background_tasks::Source,
        offset: Option<u64>,
    },
    /// Stop one background task through the CLI's own `stop_task` request
    /// (`sessions.taskStop`). Never superseded while in flight.
    TaskStop {
        session: String,
        task: String,
    },
    /// Ask the hub's diagnose harness to explain an error on screen
    /// (`desktop.diagnose`, see `crate::shell::diagnose`).
    Diagnose(crate::shell::diagnose::Subject),
    Upload {
        session: String,
        source: AttachmentSource,
    },
    Updates,
    /// Download and verify the installer from an `Updates` result's `asset`.
    DownloadUpdate {
        asset: Value,
    },
    /// Tailscale sharing and phone pairings on the connected hub.
    Remote,
    /// An owner change to sharing; answers with the refreshed `Remote` state.
    /// Its own key, so a refresh never cancels a half-applied change.
    RemoteAction(crate::topology::remote::Action),
    /// The hub's shared project registry (`config.projects` and its legacy
    /// arrays); see [`crate::workspace::projects`].
    Projects,
    /// A user-initiated pin/unpin/forget, verified against the hub's reply.
    SaveProject {
        path: String,
        change: crate::workspace::projects::Patch,
    },
    /// Record a launch's project as recently used. Its own key, so it never
    /// supersedes a user's save.
    TouchProject {
        path: String,
        at: i64,
    },
    /// Whether a directory exists on the hub and what git says about it.
    InspectProject {
        path: String,
    },
    /// One level of the hub's filesystem, for choosing a remote folder.
    BrowseFolders {
        path: String,
    },
    /// The hub's shared `agents.childFullAccess`: read (`None`) or set and
    /// verified on readback. Children are launched by the hub, so this is
    /// hub configuration, not a device preference.
    ChildAccess {
        set: Option<bool>,
    },
    /// The hub's shared `agents.jobFullAccess`: read (`None`) or set and
    /// verified on readback. The hub's job runner launches those agents.
    JobAccess {
        set: Option<bool>,
    },
    /// The hub's shared `agents.ignoreExternalMcp`: read (`None`) or set and
    /// verified on readback. New Claude sessions skip `.mcp.json`, project
    /// and user MCP servers while it is on.
    ExternalMcp {
        set: Option<bool>,
    },
    /// The hub's shared background and fleet settings that had no control:
    /// keep-warm, worktree artifact cleanup, Fleet workers' access, the
    /// manager's provider and the startup checks. Read (`None`) or change one
    /// path and verify it on readback (see [`hub_settings`]).
    HubSettings {
        set: Option<HubChange>,
    },
    /// The hub's shared `agents.autoTitle` (automatic session names): read
    /// (`None`) or change one field and verify it on readback. The owning hub
    /// writes the titles, so this is hub configuration, not a device setting.
    Titles {
        set: Option<TitleChange>,
    },
    /// The hub's default shell for new terminals (shared `terminal.shell`)
    /// and the shells its host can start: read (`None`) or set and verified
    /// on readback. It is argv[0] of the hub host's next terminal, so only
    /// the hub's owner may write it (`desktop.saveConfig`; `config.save`
    /// drops it).
    TerminalShell {
        set: Option<String>,
    },
    /// Each provider CLI's binary for Settings → Providers: the hub's shared
    /// `agents.binaries.<provider>` override, what it resolves to on the hub's
    /// host and, when that host is this machine, the version and how it
    /// updates (see [`crate::launch::provider_cli`]). `set` saves one override
    /// first (`""` returns to auto-detection) through the owner-only
    /// `desktop.saveConfig` (`config.save` drops the key), validated before
    /// it is sent and verified on readback.
    ProviderClis {
        set: Option<(String, String)>,
    },
    /// Settings' Update for one provider CLI: runs that install's own updater on
    /// this machine and reads the version again. Only ever sent by a click.
    ProviderCliUpdate {
        provider: String,
    },
    /// Downloaded project icons (`iconFile`) from the hub's
    /// `<configDir>/project-icons/`, as small PNGs keyed by file name.
    ProjectIcons {
        files: Vec<String>,
    },
    /// The hub's jobs (`jobs.list`): what the Jobs view shows.
    Jobs,
    /// One job's recent runs (`jobs.history`).
    JobHistory {
        id: String,
    },
    /// Every job's recent runs, newest first (`jobs.history` with no id).
    /// Older hubs refuse it; the view then points at each job's own runs.
    JobRuns,
    /// One owner write to a job, answered with the refreshed `jobs.list`.
    /// Never superseded: a second click while one is in flight is dropped.
    JobAction(JobAction),
    /// Every host's resources, queue and limits (`host.resources`,
    /// `queue.list {includePeers}`, `queue.targets`, `queue.config`), read
    /// together; see `hosts::Snapshot`.
    Hosts,
    /// A Hosts write, answered with a fresh snapshot. Never superseded.
    HostAction(HostAction),
    /// Where a spawn of `provider` could run (`queue.targets`), for the
    /// launch host picker. With `cwd` (the local project), each target also
    /// says where that folder is there (`resolvedCwd`, `resolvedVia`,
    /// `suggestions`).
    QueueTargets {
        provider: Option<String>,
        cwd: Option<String>,
    },
    /// Every local project against every peer (`projects.linkMatrix`) and
    /// the saved links (`projects.links`), read together; see
    /// `project_links::Snapshot`.
    ProjectLinks,
    /// Save or remove a project link, answered with `{links}`. Never
    /// superseded.
    LinkAction(LinkAction),
    /// A launch through the work queue (`queue.submit` params). Never
    /// superseded: the hub may already have enqueued it.
    QueueSubmit(Value),
    /// Projects as named groups of folders (`projectGroups.list`;
    /// docs/features/projects.md).
    ProjectGroups,
    /// Create or change a project (`projectGroups.save` with the editor's
    /// params, revision included), answered with the refreshed list plus
    /// `saved` (the project's id). Never superseded.
    SaveProjectGroup {
        params: Value,
    },
    /// Delete a project (`projectGroups.remove`); its folders and their
    /// settings are untouched. Answered with the refreshed list.
    RemoveProjectGroup {
        id: String,
        revision: u64,
    },
    /// The hub's shared archived-session document (`sessionArchive.get`):
    /// which sessions every client of this hub hides from its normal list.
    Archive,
    /// The hub's shared open-session document (`sessionOpen.get`): which
    /// sessions are open across every client; a stopped one reads as Paused.
    OpenSessions,
    /// The hub's shared finished-turn document (`sessionSeen.get`): which
    /// sessions ended a turn no client has opened since.
    Unseen,
    /// The user looked at `session`: clear its finished-turn mark on the hub
    /// (`sessionSeen.mark`), for every client.
    MarkSeen {
        session: String,
    },
    /// Hide (archive) the sidebar's ended sessions on the hub
    /// (`sessionOpen.cleanup`): every one, or those that ended at least
    /// `older_than_ms` ago. Never touches Paused or live sessions. Answers
    /// `{hidden: [ids]}`, which an undo restores.
    CleanupSessions {
        older_than_ms: Option<u64>,
    },
    /// "Not now" for the hub's cleanup prompt (`sessionOpen.snoozeCleanup`):
    /// it returns after ten more sessions end. Answers the open document.
    SnoozeCleanup,
    /// Undo a cleanup: restore exactly the ids it hid, in one archive change
    /// (`sessionArchive.setMany` with `archived: false`).
    UndoCleanup {
        sessions: Vec<String>,
    },
    /// Archive or restore one session on the hub. View state only: the stop
    /// that archiving a live session also needs is [`Request::EndSession`].
    /// Its own key, and never superseded, so archiving two sessions quickly
    /// keeps both.
    SetArchive {
        session: String,
        archived: bool,
    },
    /// End a live session's agent process (`claude.signal` SIGTERM), as
    /// "End session" does. Archiving sends it first, so an archived session
    /// holds no running agent and resuming it starts a fresh one. Never
    /// superseded: ending two sessions quickly ends both.
    EndSession {
        session: String,
    },
    /// Claude stream: restore files to how they were at a user message
    /// (`claude.rewindFiles`). `preview` is the dry run that says what would
    /// change; only a confirmed preview is followed by the real call.
    RewindFiles {
        session: String,
        message: String,
        preview: bool,
    },
    /// A new session from this one (`agents.fork`), optionally keeping only
    /// the history before a user message. The controller opens it.
    Fork {
        session: String,
        at: Option<String>,
        label: Option<String>,
    },
    /// A linked pull request's discussion (`pr.threads`).
    PrThreads {
        url: String,
    },
    /// The open pull request for the branch checked out in `cwd`
    /// (`pr.forBranch`): what the Pull request page offers to link.
    PrForBranch {
        cwd: String,
    },
    /// Link a session to a pull request (`pr.link`), or unlink it
    /// (`pr.unlink`, `url: None`). The session's snapshot carries the result.
    PrLink {
        session: String,
        url: Option<String>,
    },
    /// Reply, comment or resolve; answers with the refreshed threads.
    PrAction(PrAction),
    /// The pull request provider a folder resolves to (`pr.detect`).
    PrDetect {
        cwd: String,
    },
    /// Whether `gh` and `az` are installed and signed in on the hub.
    PrProviders,
}

/// One change to `agents.autoTitle`; everything else in it is left alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TitleChange {
    Enabled(bool),
    /// The harness that writes every title; empty = each agent's own.
    Provider(String),
    /// `autoTitle.models[provider]`; empty = that harness's own default.
    Model {
        provider: String,
        model: String,
    },
}

/// Whether `model` can be a `provider` id (the hub's `text::serves`, desktop's
/// `isForeignModel`): decides when the legacy single `autoTitle.model` means
/// something for that harness.
pub fn title_model_serves(provider: &Provider, model: &str) -> bool {
    let model = model.trim().to_lowercase();
    match provider {
        Provider::Claude => {
            [
                "default",
                "haiku",
                "sonnet",
                "sonnet[1m]",
                "opus",
                "opusplan",
                "fable",
            ]
            .contains(&model.as_str())
                || model.starts_with("claude-")
        }
        Provider::Codex => {
            model.starts_with("gpt-")
                || model.starts_with("codex-")
                || model
                    .strip_prefix('o')
                    .or_else(|| model.strip_prefix("gpt"))
                    .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        }
        Provider::Antigravity => !model.is_empty(),
        _ => false,
    }
}

/// The title model a harness actually uses: its own row, else the legacy
/// field where it can serve it, else "" (the harness default; Claude's is
/// Haiku on both the hub and desktop).
pub fn effective_title_model(settings: &Value, provider: &Provider) -> String {
    let own = settings["models"][provider.as_str()].as_str().unwrap_or("");
    if !own.is_empty() {
        return own.to_owned();
    }
    let legacy = settings["legacyModel"].as_str().unwrap_or("");
    if title_model_serves(provider, legacy) {
        legacy.to_owned()
    } else {
        String::new()
    }
}

impl TitleChange {
    fn patch(&self) -> Value {
        let auto = match self {
            Self::Enabled(enabled) => json!({"enabled":enabled}),
            Self::Provider(provider) => json!({"provider":provider}),
            // Like desktop Settings: keep the legacy single field in step only
            // while it means the same thing on this harness, so an older
            // client reading it never disagrees.
            Self::Model { provider, model }
                if model.is_empty()
                    || title_model_serves(&Provider::from(provider.as_str()), model) =>
            {
                json!({"models":{provider:model},"model":model})
            }
            Self::Model { provider, model } => json!({"models":{provider:model}}),
        };
        json!({"agents":{"autoTitle":auto}})
    }
    fn kept(&self, state: &Value) -> bool {
        match self {
            Self::Enabled(enabled) => state["enabled"] == *enabled,
            Self::Provider(provider) => state["provider"] == provider.as_str(),
            Self::Model { provider, model } => {
                state["models"][provider.as_str()].as_str().unwrap_or("") == model
            }
        }
    }
}

/// The parts of `agents.autoTitle` the native settings show, with the shared
/// defaults applied: absent `enabled` is on, blank `provider` is the agent's.
pub fn title_settings(config: &Value) -> Value {
    let auto = &config["agents"]["autoTitle"];
    let models: serde_json::Map<String, Value> = auto["models"]
        .as_object()
        .map(|models| {
            models
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), json!(v.as_str()?.trim()))))
                .collect()
        })
        .unwrap_or_default();
    json!({
        "enabled": auto["enabled"] != false,
        "provider": auto["provider"].as_str().map(str::trim).unwrap_or(""),
        "models": models,
        "legacyModel": auto["model"].as_str().map(str::trim).unwrap_or(""),
    })
}

/// One hub setting the native Settings change, by JSON pointer into the
/// shared config. Saved as a nested patch, so the rest of its section stays.
#[derive(Clone, Debug, PartialEq)]
pub struct HubChange {
    pub pointer: &'static str,
    pub value: Value,
}

impl HubChange {
    pub fn new(pointer: &'static str, value: impl Into<Value>) -> Self {
        Self {
            pointer,
            value: value.into(),
        }
    }

    fn patch(&self) -> Value {
        self.pointer
            .split('/')
            .filter(|segment| !segment.is_empty())
            .rev()
            .fold(self.value.clone(), |inner, key| json!({ key: inner }))
    }

    /// Whether the saved config holds the value; numbers compare by value so
    /// a writer that stores 5 for 5.0 still counts.
    fn kept(&self, saved: &Value) -> bool {
        match (saved.pointer(self.pointer), &self.value) {
            (Some(Value::Number(saved)), Value::Number(sent)) => saved.as_f64() == sent.as_f64(),
            (Some(saved), sent) => saved == sent,
            (None, _) => false,
        }
    }
}

/// The request key of one provider CLI's Update: one per provider, so updating
/// Codex never supersedes a Claude update still running.
pub fn provider_cli_update_key(provider: &str) -> &'static str {
    match Provider::from(provider) {
        Provider::Claude => "provider-cli-update-claude",
        Provider::Codex => "provider-cli-update-codex",
        Provider::Antigravity => "provider-cli-update-antigravity",
        _ => "provider-cli-update-other",
    }
}

/// Providers keep-warm can warm (the hub's `WARMABLE_PROVIDERS`).
pub const KEEP_WARM_PROVIDERS: [Provider; 2] = [Provider::Claude, Provider::Codex];
/// Providers the hub accepts as `agents.managerProvider` for a Fleet Manager.
pub const MANAGER_PROVIDERS: [Provider; 5] = [
    Provider::Claude,
    Provider::Codex,
    Provider::Antigravity,
    Provider::Copilot,
    Provider::OpenCode,
];

/// The hub settings native shows in Settings → Background and Agents, with
/// the hub's own defaults applied so a missing key reads as what it does.
pub fn hub_settings(config: &Value) -> Value {
    let warm = &config["claude"]["keepWarm"];
    let providers: Vec<String> = match &warm["providers"] {
        Value::Null => vec![Provider::Claude.as_str().into()],
        Value::Array(list) => list
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => vec![],
    };
    let cleanup = &config["agents"]["artifactCleanup"];
    let manager = config["agents"]["managerProvider"]
        .as_str()
        .map(str::trim)
        .filter(|p| MANAGER_PROVIDERS.contains(&Provider::from(*p)))
        .unwrap_or(Provider::Claude.as_str());
    json!({
        "keepWarm": {
            "enabled": warm["enabled"] == true,
            "providers": providers,
            "mode": warm["mode"].as_str().unwrap_or("auto"),
            "intervalHours": warm["intervalHours"].as_f64().unwrap_or(5.0),
            "dailyAt": warm["dailyAt"].as_str().unwrap_or("08:00"),
        },
        "artifactCleanup": {
            // The scheduler runs unless `enabled` is present and not true.
            "enabled": cleanup.get("enabled").is_none_or(|e| *e == Value::Bool(true)),
            "minAgeHours": cleanup["minAgeHours"].as_f64().unwrap_or(1.0),
            "worktreeRoot": config["agents"]["worktreeRoot"].as_str().map(str::trim).unwrap_or(""),
        },
        "fleetFullAccess": config["agents"]["fleetFullAccess"] == true,
        "managerProvider": manager,
        "pollUsageOnBoot": config["usage"]["pollOnBoot"] != false,
        "checkProviderOnStartup": config["agents"]["checkProviderOnStartup"] != false,
        // Blank provider: the harness the error came from. Blank Claude
        // model: Sonnet (the hub's `diagnose::target`).
        "diagnose": {
            "provider": config["agents"]["diagnose"]["provider"].as_str().map(str::trim).unwrap_or(""),
            "claudeModel": config["agents"]["diagnose"]["models"]["claude"].as_str().map(str::trim).unwrap_or(""),
        },
    })
}

/// Harnesses Settings offers for Diagnose ("" = the error's own).
pub const DIAGNOSE_PROVIDERS: [&str; 3] = ["", "claude", "codex"];
/// Claude models Settings offers for Diagnose ("" = the hub's default, Sonnet).
pub const DIAGNOSE_CLAUDE_MODELS: [&str; 3] = ["", "haiku", "opus"];

/// `dailyAt` moved by whole hours, wrapping at midnight; minutes are kept.
/// An unparseable time starts from 08:00.
pub fn shift_daily_at(at: &str, hours: i32) -> String {
    let (h, m) = at
        .split_once(':')
        .and_then(|(h, m)| Some((h.trim().parse::<i32>().ok()?, m.trim().parse::<i32>().ok()?)))
        .filter(|(h, m)| (0..24).contains(h) && (0..60).contains(m))
        .unwrap_or((8, 0));
    format!("{:02}:{:02}", (h + hours).rem_euclid(24), m)
}

#[derive(Clone, Debug)]
pub enum AttachmentSource {
    File(PathBuf),
    Image {
        name: String,
        bytes: Arc<Vec<u8>>,
    },
    #[cfg(target_os = "windows")]
    WindowsClipboard,
}

impl Request {
    pub fn key(&self) -> &'static str {
        match self {
            Self::FilePreview { .. } => "file-preview",
            Self::SaveFile { .. } => "file-save",
            Self::ListDir { .. } => "file-tree",
            Self::Previews { .. } => "previews",
            Self::DocumentImages { .. } => "document-images",
            Self::CardDiff { .. } => "card-diff",
            Self::TurnChanges { .. } => "turn-changes",
            Self::Recent => "recent",
            Self::HistoryPage {
                cursor: Some(_), ..
            } => "recent-more",
            Self::HistoryPage { cursor: None, .. } => "recent-search",
            Self::ForgetSession { .. } => "session-forget",
            Self::Changes { .. } => "changes",
            Self::Diff { .. } | Self::CommitDiff { .. } => "diff",
            Self::Log { .. } => "git-log",
            Self::Git(_) => "git-action",
            Self::Setup { .. } => "setup",
            Self::History { .. } => "history",
            Self::SubagentHistory { .. } => "subagent-history",
            Self::TaskOutput { .. } => "task-output",
            Self::TaskStop { .. } => "task-stop",
            Self::Diagnose(_) => "diagnose",
            Self::Upload { .. } => "upload",
            Self::Updates => "updates",
            Self::DownloadUpdate { .. } => "update-download",
            Self::Remote => "remote",
            Self::RemoteAction(_) => "remote-action",
            Self::Projects => "projects",
            Self::SaveProject { .. } => "project-save",
            Self::TouchProject { .. } => "project-touch",
            Self::InspectProject { .. } => "project-inspect",
            Self::BrowseFolders { .. } => "project-browse",
            Self::ProjectIcons { .. } => "project-icons",
            Self::ChildAccess { .. } => "child-access",
            Self::JobAccess { .. } => "job-access",
            Self::ExternalMcp { .. } => "external-mcp",
            Self::HubSettings { .. } => "hub-settings",
            Self::Titles { .. } => "titles",
            Self::TerminalShell { .. } => "terminal-shell",
            Self::ProviderClis { .. } => "provider-clis",
            Self::ProviderCliUpdate { provider } => provider_cli_update_key(provider),
            Self::Jobs => "jobs",
            Self::JobHistory { .. } => "job-history",
            Self::JobRuns => "job-runs",
            Self::JobAction(_) => "job-action",
            Self::Hosts => "hosts",
            Self::HostAction(_) => "host-action",
            Self::QueueTargets { .. } => "queue-targets",
            Self::ProjectLinks => "project-links",
            Self::LinkAction(_) => "link-action",
            Self::QueueSubmit(_) => "queue-submit",
            Self::ProjectGroups => "project-groups",
            Self::SaveProjectGroup { .. } => "project-group-save",
            Self::RemoveProjectGroup { .. } => "project-group-remove",
            Self::Archive => "archive",
            Self::OpenSessions => "session-open",
            Self::Unseen => "session-unseen",
            Self::MarkSeen { .. } => "session-seen",
            Self::CleanupSessions { .. } => "session-cleanup",
            Self::SnoozeCleanup => "session-snooze",
            Self::UndoCleanup { .. } => "session-undo",
            Self::SetArchive { .. } => "archive-set",
            Self::EndSession { .. } => "session-end",
            Self::RewindFiles { .. } => "rewind-files",
            Self::Fork { .. } => "fork",
            Self::PrThreads { .. } => "pr-threads",
            Self::PrForBranch { .. } => "pr-branch",
            Self::PrLink { .. } => "pr-link",
            Self::PrAction(_) => "pr-action",
            Self::PrDetect { .. } => "pr-detect",
            Self::PrProviders => "pr-providers",
        }
    }

    /// The bus method behind a history control, for hiding it from a
    /// connection that cannot call it.
    pub fn method(&self) -> Option<&'static str> {
        match self {
            // Hubs before shared finished-turn marks do not list these.
            Self::Unseen => Some(methods::SESSION_SEEN_GET),
            Self::MarkSeen { .. } => Some(methods::SESSION_SEEN_MARK),
            Self::RewindFiles { .. } => Some(methods::CLAUDE_REWIND_FILES),
            Self::Fork { .. } => Some(methods::AGENTS_FORK),
            Self::PrThreads { .. } => Some("pr.threads"),
            Self::PrForBranch { .. } => Some("pr.forBranch"),
            Self::PrLink { url: Some(_), .. } => Some("pr.link"),
            Self::PrLink { url: None, .. } => Some("pr.unlink"),
            Self::PrAction(PrAction::Reply { .. }) => Some("pr.reply"),
            Self::PrAction(PrAction::Comment { .. }) => Some("pr.comment"),
            Self::PrAction(PrAction::Resolve { .. }) => Some("pr.resolve"),
            Self::PrDetect { .. } => Some("pr.detect"),
            Self::PrProviders => Some("pr.providers"),
            Self::HistoryPage { .. } => Some(methods::SESSIONS_HISTORY),
            Self::ForgetSession { .. } => Some(methods::SESSIONS_FORGET),
            Self::EndSession { .. } => Some(methods::CLAUDE_SIGNAL),
            Self::ProjectGroups => Some(methods::PROJECT_GROUPS_LIST),
            Self::Diagnose(_) => Some(methods::DESKTOP_DIAGNOSE),
            Self::SaveProjectGroup { .. } => Some(methods::PROJECT_GROUPS_SAVE),
            Self::RemoveProjectGroup { .. } => Some(methods::PROJECT_GROUPS_REMOVE),
            _ => None,
        }
    }
    pub async fn run(&self, backend: &Backend) -> Result<Value> {
        match self {
            Self::FilePreview { target, .. } => {
                let fail = |e: anyhow::Error| {
                    anyhow::anyhow!(crate::conversation::links::read_error(
                        target,
                        &e.to_string()
                    ))
                };
                match target.kind {
                    crate::conversation::links::FileKind::Text => {
                        let value = backend
                            .call(methods::FS_READ, json!({"path":target.path}))
                            .await
                            .map_err(fail)?;
                        let contents = value["contents"]
                            .as_str()
                            .ok_or_else(|| anyhow::anyhow!("The hub returned no file contents."))?;
                        crate::conversation::links::check_text(contents)?;
                        Ok(value)
                    }
                    crate::conversation::links::FileKind::Image => {
                        let value = backend
                            .call(methods::FS_READ_IMAGE, json!({"path":target.path}))
                            .await
                            .map_err(fail)?;
                        tokio::task::spawn_blocking(move || full_image(value))
                            .await?
                            .map_err(fail)
                    }
                }
            }
            Self::SaveFile {
                path,
                contents,
                base,
                force,
                ..
            } => save_file(backend, path, contents, base, *force).await,
            Self::ListDir {
                path,
                include_ignored,
            } => {
                let value = backend
                    .call(
                        methods::FS_LIST_ENTRIES,
                        json!({"path":path,"includeIgnored":include_ignored,"markTracked":true}),
                    )
                    .await?;
                ensure!(
                    value["entries"].is_array(),
                    "The hub returned no directory entries."
                );
                Ok(value)
            }
            Self::Previews { paths } => {
                let mut previews = serde_json::Map::new();
                for path in paths.iter().take(8) {
                    let preview = backend
                        .call(methods::FS_READ_IMAGE, json!({"path":path}))
                        .await;
                    let preview = match preview {
                        Ok(value) => tokio::task::spawn_blocking(move || thumbnail(value))
                            .await
                            .unwrap_or_else(|e| Err(e.into())),
                        Err(error) => Err(error),
                    };
                    previews.insert(
                        path.clone(),
                        preview.unwrap_or_else(|e| json!({"error":e.to_string()})),
                    );
                }
                Ok(Value::Object(previews))
            }
            Self::DocumentImages { paths } => {
                let mut pictures = serde_json::Map::new();
                for path in paths.iter().take(crate::conversation::document::MAX_IMAGES) {
                    let picture = backend
                        .call(methods::FS_READ_IMAGE, json!({"path":path}))
                        .await;
                    let picture = match picture {
                        Ok(value) => tokio::task::spawn_blocking(move || document_picture(value))
                            .await
                            .unwrap_or_else(|e| Err(e.into())),
                        Err(error) => Err(error),
                    };
                    pictures.insert(
                        path.clone(),
                        picture.unwrap_or_else(|e| json!({"error":e.to_string()})),
                    );
                }
                Ok(Value::Object(pictures))
            }
            Self::CardDiff { session, path } => {
                backend
                    .call(
                        methods::DESKTOP_HTML_CARD_READ_DIFF,
                        json!({"ownerId":session,"target":path}),
                    )
                    .await
            }
            Self::TurnChanges { cwd, .. } => {
                let (status, staged, unstaged) = tokio::join!(
                    backend.call(methods::GIT_STATUS, json!({"cwd":cwd})),
                    backend.call(methods::GIT_NUMSTAT, json!({"cwd":cwd,"staged":true})),
                    backend.call(methods::GIT_NUMSTAT, json!({"cwd":cwd,"staged":false}))
                );
                Ok(json!({"status":status?,"staged":staged?,"unstaged":unstaged?}))
            }
            Self::Recent => {
                match backend
                    .call(methods::SESSIONS_HISTORY, json!({"limit": HISTORY_PAGE}))
                    .await
                    .ok()
                    .and_then(|page| history_page(page, "", None))
                {
                    Some(page) => Ok(page),
                    // An older hub (or one that refuses this connection the
                    // method) still has the in-memory recent list.
                    None => backend.call(methods::SESSIONS_RECENT, json!({})).await,
                }
            }
            Self::HistoryPage { query, cursor } => {
                let mut params = json!({"limit": HISTORY_PAGE});
                if !query.trim().is_empty() {
                    params["query"] = json!(query.trim());
                }
                if let Some(cursor) = cursor {
                    params["cursor"] = json!(cursor);
                }
                let page = backend.call(methods::SESSIONS_HISTORY, params).await?;
                history_page(page, query.trim(), cursor.as_deref())
                    .ok_or_else(|| anyhow::anyhow!("The hub returned an invalid history page."))
            }
            Self::ForgetSession { session } => {
                backend
                    .call(methods::SESSIONS_FORGET, json!({"sessionId": session}))
                    .await
            }
            Self::ProjectGroups => backend.call(methods::PROJECT_GROUPS_LIST, json!({})).await,
            Self::SaveProjectGroup { params } => {
                let saved = backend
                    .call(methods::PROJECT_GROUPS_SAVE, params.clone())
                    .await?;
                let mut list = backend
                    .call(methods::PROJECT_GROUPS_LIST, json!({}))
                    .await?;
                list["saved"] = saved["id"].clone();
                Ok(list)
            }
            Self::RemoveProjectGroup { id, revision } => {
                backend
                    .call(
                        methods::PROJECT_GROUPS_REMOVE,
                        json!({"id":id,"revision":revision}),
                    )
                    .await?;
                backend.call(methods::PROJECT_GROUPS_LIST, json!({})).await
            }
            Self::Jobs => backend.call(methods::JOBS_LIST, json!({})).await,
            Self::JobHistory { id } => backend.call(methods::JOBS_HISTORY, json!({"id":id})).await,
            Self::JobRuns => backend.call(methods::JOBS_HISTORY, json!({})).await,
            Self::JobAction(action) => {
                match action {
                    JobAction::Save(spec) => {
                        backend.call(methods::JOBS_UPSERT, spec.clone()).await?;
                    }
                    JobAction::Remove(id) => {
                        backend.call(methods::JOBS_REMOVE, json!({"id":id})).await?;
                    }
                    JobAction::Run(id) => {
                        let started = backend.call(methods::JOBS_RUN, json!({"id":id})).await?;
                        if started["started"] != true {
                            let reason = started["reason"].as_str().unwrap_or("it did not start");
                            bail!("The job did not run: {reason}");
                        }
                    }
                }
                backend.call(methods::JOBS_LIST, json!({})).await
            }
            Self::Hosts => Ok(backend.hosts_snapshot().await),
            Self::HostAction(action) => {
                match action {
                    HostAction::Cancel { id, host } => {
                        backend.queue_cancel(id, host).await?;
                    }
                    HostAction::SetConfig(patch) => {
                        ensure!(patch.is_object(), "A limits change must be an object.");
                        backend.queue_set_config(patch.clone()).await?;
                    }
                }
                Ok(backend.hosts_snapshot().await)
            }
            Self::QueueTargets { provider, cwd } => {
                backend
                    .queue_targets(provider.as_deref(), cwd.as_deref())
                    .await
            }
            Self::ProjectLinks => Ok(backend.project_links_snapshot().await),
            Self::LinkAction(action) => {
                let links = match action {
                    LinkAction::Set {
                        local_path,
                        peer,
                        peer_path,
                    } => {
                        ensure!(
                            crate::launch::absolute_directory(peer_path),
                            "Choose a full folder path on {peer}."
                        );
                        backend
                            .project_set_link(local_path, peer, peer_path)
                            .await?
                    }
                    LinkAction::Remove { local_path, peer } => {
                        backend.project_remove_link(local_path, peer).await?
                    }
                };
                ensure!(
                    crate::workspace::project_links::parse_links(&links).is_some(),
                    "The hub saved the link but did not list the links."
                );
                Ok(links)
            }
            Self::QueueSubmit(params) => {
                let submitted = backend.queue_submit(params.clone()).await?;
                ensure!(
                    crate::topology::hosts::parse_submitted(&submitted).is_some(),
                    "The hub accepted the work but did not say where it landed."
                );
                Ok(submitted)
            }
            Self::RewindFiles {
                session,
                message,
                preview,
            } => {
                ensure!(
                    crate::sessions::session_controls::usable_uuid(message),
                    "This message cannot be named to Claude."
                );
                backend
                    .call(
                        methods::CLAUDE_REWIND_FILES,
                        json!({"sessionId":session,"userMessageId":message,"preview":preview}),
                    )
                    .await
            }
            Self::Fork { session, at, label } => {
                let mut params = json!({"sessionId":session});
                if let Some(at) = at {
                    ensure!(
                        crate::sessions::session_controls::usable_uuid(at),
                        "This message cannot be named to the agent."
                    );
                    params["atMessageId"] = json!(at);
                }
                if let Some(label) = label.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
                    params["label"] = json!(label);
                }
                let value = backend.call(methods::AGENTS_FORK, params).await?;
                ensure!(
                    value["sessionId"].as_str().is_some_and(|id| !id.is_empty()),
                    "The fork returned no session id; refresh before trying again"
                );
                Ok(value)
            }
            Self::PrThreads { url } => backend.call("pr.threads", json!({"url":url})).await,
            Self::PrDetect { cwd } => backend.call("pr.detect", json!({"cwd":cwd})).await,
            Self::PrProviders => backend.call("pr.providers", json!({})).await,
            Self::PrForBranch { cwd } => backend.call("pr.forBranch", json!({"cwd":cwd})).await,
            Self::PrLink { session, url } => match url {
                Some(url) => {
                    let value = backend
                        .call("pr.link", json!({"sessionId":session,"url":url.trim()}))
                        .await?;
                    ensure!(
                        value["ok"] != false,
                        "{}",
                        value["error"]
                            .as_str()
                            .unwrap_or("The hub did not link the pull request")
                    );
                    Ok(value)
                }
                None => {
                    backend
                        .call("pr.unlink", json!({"sessionId":session}))
                        .await
                }
            },
            Self::PrAction(action) => {
                let (method, params) = match action {
                    PrAction::Reply { url, thread, body } => {
                        ("pr.reply", json!({"url":url,"threadId":thread,"body":body}))
                    }
                    PrAction::Comment { url, body } => {
                        ("pr.comment", json!({"url":url,"body":body}))
                    }
                    PrAction::Resolve {
                        url,
                        thread,
                        resolved,
                    } => (
                        "pr.resolve",
                        json!({"url":url,"threadId":thread,"resolved":resolved}),
                    ),
                };
                backend.call(method, params).await?;
                backend
                    .call("pr.threads", json!({"url":action.url()}))
                    .await
            }
            Self::Archive => archive_document(
                backend
                    .call(methods::SESSION_ARCHIVE_GET, json!({}))
                    .await?,
            ),
            Self::OpenSessions => {
                open_document(backend.call(methods::SESSION_OPEN_GET, json!({})).await?)
            }
            Self::Unseen => {
                unseen_document(backend.call(methods::SESSION_SEEN_GET, json!({})).await?)
            }
            Self::MarkSeen { session } => unseen_document(
                backend
                    .call(methods::SESSION_SEEN_MARK, json!({"sessionId": session}))
                    .await?,
            ),
            Self::CleanupSessions { older_than_ms } => {
                let params = match older_than_ms {
                    Some(ms) => json!({"olderThanMs": ms}),
                    None => json!({}),
                };
                let value = backend.call(methods::SESSION_OPEN_CLEANUP, params).await?;
                ensure!(
                    value["hidden"]
                        .as_array()
                        .is_some_and(|ids| ids.iter().all(Value::is_string)),
                    "The hub did not say which sessions it hid."
                );
                Ok(value)
            }
            Self::SnoozeCleanup => open_document(
                backend
                    .call(methods::SESSION_OPEN_SNOOZE_CLEANUP, json!({}))
                    .await?,
            ),
            Self::UndoCleanup { sessions } => archive_document(
                backend
                    .call(
                        methods::SESSION_ARCHIVE_SET_MANY,
                        json!({"sessionIds":sessions,"archived":false}),
                    )
                    .await?,
            ),
            Self::EndSession { session } => {
                backend
                    .call(
                        methods::CLAUDE_SIGNAL,
                        json!({"sessionId":session,"signal":"SIGTERM"}),
                    )
                    .await
            }
            Self::SetArchive { session, archived } => {
                let document = archive_document(
                    backend
                        .call(
                            methods::SESSION_ARCHIVE_SET,
                            json!({"sessionId":session,"archived":archived}),
                        )
                        .await?,
                )?;
                ensure!(
                    crate::wire::dto::session_sets::archive_set(&document)?.contains(session)
                        == *archived,
                    "The hub did not save the archive change; try again"
                );
                Ok(document)
            }
            Self::Projects => {
                let mut revision = backend.project_write().await;
                let config = backend.call(methods::CONFIG_GET, json!({})).await?;
                Ok(project_snapshot(&config, &mut revision))
            }
            Self::SaveProject { path, change } => save_project(backend, path, change).await,
            Self::TouchProject { path, at } => {
                save_project(
                    backend,
                    path,
                    &crate::workspace::projects::Patch::Touch(*at),
                )
                .await
            }
            Self::InspectProject { path } => inspect_project(backend, path).await,
            Self::BrowseFolders { path } => {
                backend
                    .call(methods::FS_LIST_DIR, json!({"path":path}))
                    .await
            }
            Self::ChildAccess { set } => {
                let config = match set {
                    // `agents` deep-merges on save, so only this key changes.
                    Some(enabled) => {
                        let saved = backend
                            .call(
                                methods::CONFIG_SAVE,
                                json!({"agents":{"childFullAccess":enabled}}),
                            )
                            .await?;
                        ensure!(
                            (saved["agents"]["childFullAccess"] == true) == *enabled,
                            "The hub did not save the setting (its config may be busy); try again"
                        );
                        saved
                    }
                    None => backend.call(methods::CONFIG_GET, json!({})).await?,
                };
                Ok(json!({
                    "childFullAccess": config["agents"]["childFullAccess"] == true,
                    "fleetFullAccess": config["agents"]["fleetFullAccess"] == true,
                }))
            }
            Self::JobAccess { set } => {
                let config = match set {
                    // `agents` deep-merges on save, so only this key changes.
                    Some(enabled) => {
                        let saved = backend
                            .call(
                                methods::CONFIG_SAVE,
                                json!({"agents":{"jobFullAccess":enabled}}),
                            )
                            .await?;
                        ensure!(
                            (saved["agents"]["jobFullAccess"] == true) == *enabled,
                            "The hub did not save the setting (its config may be busy); try again"
                        );
                        saved
                    }
                    None => backend.call(methods::CONFIG_GET, json!({})).await?,
                };
                Ok(json!({"jobFullAccess": config["agents"]["jobFullAccess"] == true}))
            }
            Self::ExternalMcp { set } => {
                let config = match set {
                    // `agents` deep-merges on save, so only this key changes.
                    Some(ignore) => {
                        let saved = backend
                            .call(
                                methods::CONFIG_SAVE,
                                json!({"agents":{"ignoreExternalMcp":ignore}}),
                            )
                            .await?;
                        ensure!(
                            (saved["agents"]["ignoreExternalMcp"] == true) == *ignore,
                            "The hub did not save the setting (its config may be busy); try again"
                        );
                        saved
                    }
                    None => backend.call(methods::CONFIG_GET, json!({})).await?,
                };
                Ok(json!({"ignoreExternalMcp": config["agents"]["ignoreExternalMcp"] == true}))
            }
            Self::HubSettings { set } => {
                let config = match set {
                    // Objects deep-merge on save, so only this path changes.
                    Some(change) => {
                        let saved = backend.call(methods::CONFIG_SAVE, change.patch()).await?;
                        ensure!(
                            change.kept(&saved),
                            "The hub did not save the setting (its config may be busy); try again"
                        );
                        saved
                    }
                    None => backend.call(methods::CONFIG_GET, json!({})).await?,
                };
                Ok(hub_settings(&config))
            }
            Self::Titles { set } => {
                let config = match set {
                    // `agents` deep-merges on save, so only this field changes.
                    Some(change) => {
                        let saved = backend.call(methods::CONFIG_SAVE, change.patch()).await?;
                        ensure!(
                            change.kept(&title_settings(&saved)),
                            "The hub did not save the setting (its config may be busy); try again"
                        );
                        saved
                    }
                    None => backend.call(methods::CONFIG_GET, json!({})).await?,
                };
                Ok(title_settings(&config))
            }
            Self::TerminalShell { set } => {
                let config = match set {
                    Some(shell) => {
                        let saved = backend
                            .call(
                                methods::DESKTOP_SAVE_CONFIG,
                                json!({"partial":{"terminal":{"shell":shell}}}),
                            )
                            .await?;
                        ensure!(
                            crate::sessions::terminal::configured_shell(&saved) == *shell,
                            "The hub did not save the setting (its config may be busy); try again"
                        );
                        saved
                    }
                    None => backend.call(methods::CONFIG_GET, json!({})).await?,
                };
                let listed = backend.call(methods::TERMINALS_SHELLS, json!({})).await;
                Ok(crate::sessions::terminal::shell_settings(&config, listed))
            }
            Self::ProviderClis { set } => {
                use crate::launch::provider_cli as bins;
                let local = backend.on_this_machine().await;
                if let Some((provider, raw)) = set {
                    ensure!(
                        bins::PROVIDERS.contains(&provider.as_str()),
                        "Unknown provider"
                    );
                    let value = match raw.trim() {
                        "" => String::new(),
                        // Only the hub's host can check its own files.
                        _ if local => bins::validate(raw, bins::home_dir().as_deref())
                            .map_err(|e| anyhow::anyhow!(e))?
                            .to_string_lossy()
                            .into_owned(),
                        typed => typed.to_owned(),
                    };
                    let saved = backend
                        .call(
                            methods::DESKTOP_SAVE_CONFIG,
                            json!({"partial":{"agents":{"binaries":{provider.as_str(): &value}}}}),
                        )
                        .await?;
                    ensure!(
                        saved["agents"]["binaries"][provider.as_str()]
                            .as_str()
                            .unwrap_or("")
                            .trim()
                            == value,
                        "The hub did not save the setting (its config may be busy); try again"
                    );
                }
                let checks = backend
                    .call(methods::PROVIDERS_CHECK_ALL, json!({}))
                    .await?;
                Ok(bins::report(&checks, local).await)
            }
            Self::ProviderCliUpdate { provider } => {
                ensure!(
                    backend.on_this_machine().await,
                    "Updates run only when the hub is on this machine; run the command on the hub's machine."
                );
                let checks = backend
                    .call(methods::PROVIDERS_CHECK_ALL, json!({}))
                    .await?;
                crate::launch::provider_cli::update(provider, &checks)
                    .await
                    .map_err(|e| anyhow::anyhow!(e))
            }
            Self::ProjectIcons { files } => {
                let mut icons = serde_json::Map::new();
                for file in files.iter().take(16) {
                    let icon = match backend
                        .call(methods::UI_ASSET, json!({"file":file,"kind":"icon"}))
                        .await
                    {
                        Ok(value) => tokio::task::spawn_blocking(move || project_icon(&value))
                            .await
                            .unwrap_or_else(|e| Err(e.into())),
                        Err(error) => Err(error),
                    };
                    icons.insert(
                        file.clone(),
                        icon.unwrap_or_else(|e| json!({"error":e.to_string()})),
                    );
                }
                Ok(Value::Object(icons))
            }
            Self::Remote => crate::topology::remote::state(backend).await,
            Self::RemoteAction(action) => crate::topology::remote::apply(backend, action).await,
            Self::Changes { cwd } => backend.call(methods::GIT_STATUS, json!({"cwd":cwd})).await,
            Self::Diff {
                cwd,
                path,
                staged,
                untracked,
            } => {
                backend
                    .call(
                        methods::GIT_DIFF,
                        json!({"cwd":cwd,"path":path,"staged":staged,"untracked":untracked}),
                    )
                    .await
            }
            Self::Log { cwd } => {
                let value = backend
                    .call(methods::GIT_LOG, json!({"cwd":cwd,"limit":50}))
                    .await?;
                ensure!(value["commits"].is_array(), "The hub returned no commits.");
                Ok(value)
            }
            Self::CommitDiff { cwd, hash } => {
                backend
                    .call(methods::GIT_COMMIT_DIFF, json!({"cwd":cwd,"hash":hash}))
                    .await
            }
            Self::Git(action) => {
                let (method, params) = match action {
                    GitAction::Stage { cwd, path } => (
                        methods::GIT_STAGE,
                        json!({"cwd":cwd,"path":path.as_deref().unwrap_or("")}),
                    ),
                    GitAction::Unstage { cwd, path } => (
                        methods::GIT_UNSTAGE,
                        json!({"cwd":cwd,"path":path.as_deref().unwrap_or("")}),
                    ),
                    GitAction::Commit { cwd, message } => {
                        ensure!(!message.trim().is_empty(), "Write a commit message first.");
                        (methods::GIT_COMMIT, json!({"cwd":cwd,"message":message}))
                    }
                    GitAction::Push { cwd } => (methods::GIT_PUSH, json!({"cwd":cwd})),
                    GitAction::Pull { cwd } => (methods::GIT_PULL, json!({"cwd":cwd})),
                    GitAction::Discard { cwd, path } => {
                        ensure!(!path.is_empty(), "Choose a file to discard.");
                        (methods::GIT_DISCARD, json!({"cwd":cwd,"path":path}))
                    }
                };
                let value = backend.call(method, params).await?;
                ensure!(
                    value["ok"] != false,
                    "{}",
                    value["error"]
                        .as_str()
                        .unwrap_or("The hub did not apply the git change.")
                );
                Ok(value)
            }
            Self::History { session } => {
                history_document(backend.conversation(session, None).await?)
            }
            Self::SubagentHistory { session, agent } => {
                let value = backend
                    .call(
                        methods::SESSIONS_SUBAGENT_CONVERSATION,
                        json!({"sessionId":session,"agentId":agent}),
                    )
                    .await?;
                ensure!(!value.is_null(), "Child transcript is not available yet");
                ensure!(
                    value["session_id"].as_str().is_none_or(|id| id == session)
                        && value["agent_id"].as_str().is_none_or(|id| id == agent),
                    "Child transcript belongs to another session"
                );
                let snapshot: crate::conversation::transcript::ConversationSnapshot =
                    serde_json::from_value(value)?;
                let first_seq = snapshot.first_seq;
                let mut transcript = crate::conversation::transcript::Transcript::default();
                transcript.snapshot(snapshot);
                let rows: Vec<_> = transcript.rows.iter().map(AsRef::as_ref).collect();
                Ok(json!({"rows":rows,"first_seq":first_seq,
                    "omitted":transcript.omitted,"session_id":session,"agent_id":agent}))
            }
            Self::TaskOutput {
                session,
                task,
                source,
                offset,
            } => {
                let mut params = json!({"sessionId":session,"taskId":task,
                    "maxBytes":crate::sessions::background_tasks::READ_BYTES});
                if let Some(offset) = offset {
                    params["offset"] = json!(offset);
                }
                if *source == crate::sessions::background_tasks::Source::Redirect {
                    params["source"] = json!("redirect");
                }
                let value = backend.call(methods::SESSIONS_TASK_OUTPUT, params).await?;
                ensure!(
                    value["task_id"].as_str() == Some(task.as_str())
                        && value["session_id"].as_str().is_none_or(|id| id == session),
                    "The log belongs to another task"
                );
                Ok(value)
            }
            Self::Diagnose(subject) => backend.diagnose(subject.params()).await,
            Self::TaskStop { session, task } => {
                backend
                    .call(
                        methods::SESSIONS_TASK_STOP,
                        json!({"sessionId":session,"taskId":task}),
                    )
                    .await
            }
            Self::Setup { provider, check } => {
                let installed = backend
                    .call(methods::PROVIDERS_CHECK_ALL, json!({}))
                    .await?;
                let readiness = backend
                    .call(
                        methods::DESKTOP_PROVIDER_READINESS,
                        json!({"provider":provider,"check":check}),
                    )
                    .await;
                Ok(
                    json!({"installed":installed,"readiness":readiness.as_ref().ok(),"readinessError":readiness.err().map(|e| e.to_string())}),
                )
            }
            Self::Upload { source, .. } => {
                let source = source.clone();
                let (name, bytes) = tokio::task::spawn_blocking(move || -> Result<_> {
                    match source {
                        AttachmentSource::Image { name, bytes } => {
                            normalize_clipboard(name, &bytes)
                        }
                        #[cfg(target_os = "windows")]
                        AttachmentSource::WindowsClipboard => {
                            let mut clipboard = arboard::Clipboard::new()?;
                            let data = clipboard.get_image()?;
                            ensure!(
                                data.width <= 8192
                                    && data.height <= 8192
                                    && data.width.saturating_mul(data.height) <= 16_000_000,
                                "Screenshot dimensions exceed the 16 megapixel limit"
                            );
                            let image = image::RgbaImage::from_raw(
                                data.width as u32,
                                data.height as u32,
                                data.bytes.into_owned(),
                            )
                            .ok_or_else(|| anyhow::anyhow!("Invalid clipboard bitmap"))?;
                            encode_png(image::DynamicImage::ImageRgba8(image))
                        }
                        AttachmentSource::File(path) => {
                            use std::io::Read;
                            let file = std::fs::File::open(&path)?;
                            ensure!(
                                file.metadata()?.len() <= MAX_ATTACHMENT_BYTES as u64,
                                "Attachment exceeds 8 MiB"
                            );
                            let mut bytes = Vec::new();
                            file.take((MAX_ATTACHMENT_BYTES + 1) as u64)
                                .read_to_end(&mut bytes)?;
                            Ok((
                                path.file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned(),
                                bytes,
                            ))
                        }
                    }
                })
                .await??;
                validate_attachment(&name, bytes.len())?;
                let response = backend.call(methods::FILES_UPLOAD, json!({"name":name,"dataBase64":base64::engine::general_purpose::STANDARD.encode(bytes)})).await?;
                let path = response["path"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("Upload returned no path"))?;
                ensure!(
                    !path.contains(['\n', '\r', ']']),
                    "Upload returned an invalid path"
                );
                Ok(json!({"name":name,"path":path}))
            }
            Self::Updates => crate::shell::updates::check(&installed_version()).await,
            Self::DownloadUpdate { asset } => {
                let path = crate::shell::updates::download(asset).await?;
                Ok(json!({"installer": path, "version": asset["version"]}))
            }
        }
    }
}

/// Local projection metadata only, never sent to config.save. Allocate while
/// holding the hub transaction guard, before another read/write can begin.
fn project_snapshot(config: &Value, revision: &mut u64) -> Value {
    *revision += 1;
    let mut snapshot = crate::workspace::projects::registry(config);
    snapshot["revision"] = json!(*revision);
    snapshot
}

/// Read, patch and write back the shared registry, then confirm the hub kept
/// the change: `config.save` answers a skipped write with the old config.
/// The whole round holds the hub's project-write lock, so a pin and a launch
/// touch (separate request keys, separate receipts) cannot both read the same
/// map and have the later wholesale save erase the earlier change.
async fn save_project(
    backend: &Backend,
    path: &str,
    change: &crate::workspace::projects::Patch,
) -> Result<Value> {
    // A new icon URL is fetched by the hub (desktop.downloadProjectIcon:
    // http(s) only, image types only, 2 MiB, content-addressed) BEFORE the
    // registry transaction, so a slow host never holds the write lock and a
    // failed download saves nothing rather than a half-applied identity.
    let resolved;
    let change = match change {
        crate::workspace::projects::Patch::Identity(identity) => {
            let mut identity = identity.normalized()?;
            if !identity.favicon.is_empty() && identity.icon_file.is_empty() {
                let stored = backend
                    .call(
                        methods::DESKTOP_DOWNLOAD_PROJECT_ICON,
                        json!({"url":identity.favicon}),
                    )
                    .await
                    .map_err(|e| anyhow::anyhow!("Couldn't download the icon: {e}"))?;
                ensure!(
                    stored["ok"] != false,
                    "Couldn't download the icon: {}",
                    stored["error"].as_str().unwrap_or("refused")
                );
                identity.icon_file = stored["file"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("The hub stored no icon file"))?
                    .to_owned();
                identity = identity.normalized()?;
            }
            resolved = crate::workspace::projects::Patch::Identity(identity);
            &resolved
        }
        other => other,
    };
    let mut revision = backend.project_write().await;
    let current = backend.call(methods::CONFIG_GET, json!({})).await?;
    let partial = crate::workspace::projects::patch(&current, path, change)?;
    let saved = backend.call(methods::CONFIG_SAVE, partial).await?;
    crate::workspace::projects::verify(&saved, path, change)?;
    Ok(project_snapshot(&saved, &mut revision))
}

/// Compare and write under the owning host's file lock. The distinct method
/// makes old hubs fail safely instead of ignoring a new conditional parameter.
async fn save_file(
    backend: &Backend,
    path: &str,
    contents: &str,
    base: &str,
    force: bool,
) -> Result<Value> {
    ensure!(
        contents.len() <= crate::conversation::links::MAX_EDITABLE_BYTES,
        "This file is {}; the editor saves files up to {}.",
        crate::conversation::links::size(contents.len() as u64),
        crate::conversation::links::size(crate::conversation::links::MAX_EDITABLE_BYTES as u64)
    );
    let saved = backend
        .call(
            "fs.compareWrite",
            json!({
                "path":path,"contents":contents,"expected":base,"force":force
            }),
        )
        .await?;
    if saved["saved"] == true {
        ensure!(
            saved["contents"].as_str() == Some(contents),
            "The hub returned an invalid save acknowledgement."
        );
        let readback = backend.call(methods::FS_READ, json!({"path":path})).await?;
        ensure!(
            readback["contents"].as_str() == Some(contents),
            "The file changed again after saving. Reload to see the current contents."
        );
    } else {
        ensure!(
            saved["saved"] == false && saved["conflict"].is_string(),
            "The hub does not support guarded editor saves. Update the hub and try again."
        );
    }
    Ok(saved)
}

/// `exists` comes from listing the folder; `git` from `git.status`, whose
/// failure on an existing folder is reported, not treated as a missing one.
async fn inspect_project(backend: &Backend, path: &str) -> Result<Value> {
    if let Err(error) = backend
        .call(methods::FS_LIST_DIR, json!({"path":path}))
        .await
    {
        return Ok(json!({"path":path,"exists":false,"error":error.to_string()}));
    }
    Ok(
        match backend.call(methods::GIT_STATUS, json!({"cwd":path})).await {
            Ok(status) => json!({"path":path,"exists":true,"git":{
                "branch":status["branch"],
                "changes":status["files"].as_array().map_or(0, Vec::len)
            }}),
            Err(error) => json!({"path":path,"exists":true,"gitError":error.to_string()}),
        },
    )
}

/// A viewer-sized image, decoded under the same limits as thumbnails and
/// re-encoded so the UI thread only ever uploads a bounded PNG.
fn full_image(value: Value) -> Result<Value> {
    let size = value["size"].as_u64();
    let image = decode_preview(&value)?;
    let (width, height) = (image.width(), image.height());
    let side = crate::conversation::links::MAX_IMAGE_SIDE;
    let image = if width > side || height > side {
        image.resize(side, side, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png)?;
    Ok(json!({
        "width": width,
        "height": height,
        "size": size,
        "png": base64::engine::general_purpose::STANDARD.encode(bytes.into_inner()),
    }))
}

fn decode_preview(value: &Value) -> Result<image::DynamicImage> {
    let url = value["dataUrl"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("No image preview available"))?;
    ensure!(url.len() <= 12 * 1024 * 1024, "Image preview exceeds 8 MiB");
    let encoded = url
        .split_once(";base64,")
        .ok_or_else(|| anyhow::anyhow!("Invalid preview encoding"))?
        .1;
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded)?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?)
}

/// A project icon from `ui.asset` (`dataBase64` + `mime`) as a 64 px PNG.
/// SVG is refused: native draws only bounded raster decodes.
fn project_icon(value: &Value) -> Result<Value> {
    let mime = value["mime"].as_str().unwrap_or("");
    ensure!(
        mime != "image/svg+xml",
        "SVG project icons show on the desktop app only"
    );
    let data = value["dataBase64"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("The hub returned no icon data"))?;
    ensure!(data.len() <= 3 * 1024 * 1024, "Icon exceeds 2 MiB");
    let bytes = base64::engine::general_purpose::STANDARD.decode(data)?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode()?.thumbnail(64, 64);
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png)?;
    Ok(json!({"png":base64::engine::general_purpose::STANDARD.encode(png.into_inner())}))
}

/// A document's picture as a PNG at most [`crate::conversation::document::MAX_IMAGE_WIDTH`]
/// wide (and four times that tall), never enlarged.
fn document_picture(value: Value) -> Result<Value> {
    let image = decode_preview(&value)?;
    let (wide, tall) = (
        crate::conversation::document::MAX_IMAGE_WIDTH,
        crate::conversation::document::MAX_IMAGE_WIDTH * 4,
    );
    let image = if image.width() > wide || image.height() > tall {
        image.thumbnail(wide, tall)
    } else {
        image
    };
    let (width, height) = (image.width(), image.height());
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png)?;
    Ok(
        json!({"width":width,"height":height,"png":base64::engine::general_purpose::STANDARD.encode(png.into_inner())}),
    )
}

fn thumbnail(value: Value) -> Result<Value> {
    let image = decode_preview(&value)?.thumbnail(640, 320);
    let width = image.width();
    let height = image.height();
    let (_, bytes) = encode_png(image)?;
    Ok(
        json!({"width":width,"height":height,"dataUrl":format!("data:image/png;base64,{}",base64::engine::general_purpose::STANDARD.encode(bytes))}),
    )
}

fn encode_png(image: image::DynamicImage) -> Result<(String, Vec<u8>)> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png)?;
    let bytes = bytes.into_inner();
    validate_attachment("Screenshot.png", bytes.len())?;
    Ok(("Screenshot.png".into(), bytes))
}

fn normalize_clipboard(name: String, bytes: &[u8]) -> Result<(String, Vec<u8>)> {
    ensure!(
        bytes.len() <= MAX_ATTACHMENT_BYTES,
        "Screenshot exceeds 8 MiB"
    );
    if name.ends_with(".tiff") || name.ends_with(".bmp") {
        let mut reader =
            image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(64 * 1024 * 1024);
        reader.limits(limits);
        encode_png(reader.decode()?)
    } else {
        Ok((name, bytes.to_vec()))
    }
}

pub fn validate_attachment(name: &str, len: usize) -> Result<()> {
    ensure!(
        len > 0 && len <= MAX_ATTACHMENT_BYTES,
        "Choose a nonempty attachment up to 8 MiB"
    );
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if !["png", "jpg", "jpeg", "gif", "webp", "pdf"].contains(&ext.as_str()) {
        bail!("Choose a PNG, JPG, GIF, WebP, or PDF file");
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct RequestState {
    pub number: u64,
    pub request: Request,
    pub loading: bool,
    pub value: Arc<Value>,
    pub error: Option<String>,
}

impl RequestState {
    /// This state without its answer, for code that only needs to know where
    /// the request stands.
    pub fn status(&self) -> Status<'_> {
        Status {
            number: self.number,
            request: &self.request,
            loading: self.loading,
            error: self.error.as_deref(),
        }
    }
}

/// Where a request slot stands, whatever its answer's type: the latest
/// request's number (start order) and parameters, whether it is in flight,
/// and why it failed.
#[derive(Clone, Copy, Debug)]
pub struct Status<'a> {
    pub number: u64,
    pub request: &'a Request,
    pub loading: bool,
    pub error: Option<&'a str>,
}

/// A request slot whose answer is parsed into `T` where the request
/// completes (the controller), so views read a domain type rather than the
/// hub's JSON. It keeps [`RequestState`]'s semantics: `number` orders
/// requests, `loading` covers the latest one, `error` is why it failed, and
/// `value` is the latest answer (kept through a reload only where the
/// controller says so).
#[derive(Debug)]
pub struct Slot<T> {
    pub number: u64,
    /// The latest request; `None` until one is made.
    pub request: Option<Request>,
    pub loading: bool,
    pub value: Option<Arc<T>>,
    pub error: Option<String>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            number: 0,
            request: None,
            loading: false,
            value: None,
            error: None,
        }
    }
}

impl<T> Clone for Slot<T> {
    fn clone(&self) -> Self {
        Self {
            number: self.number,
            request: self.request.clone(),
            loading: self.loading,
            value: self.value.clone(),
            error: self.error.clone(),
        }
    }
}

impl<T> Slot<T> {
    /// Where the slot stands; `None` until a request is made.
    pub fn status(&self) -> Option<Status<'_>> {
        Some(Status {
            number: self.number,
            request: self.request.as_ref()?,
            loading: self.loading,
            error: self.error.as_deref(),
        })
    }

    /// The answer, once the latest request settled without an error.
    pub fn ready(&self) -> Option<&T> {
        self.ready_shared().map(Arc::as_ref)
    }

    /// [`Self::ready`], shared.
    pub fn ready_shared(&self) -> Option<&Arc<T>> {
        if self.loading || self.error.is_some() {
            return None;
        }
        self.value.as_ref()
    }

    /// The latest request is in flight.
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Why the latest request failed, once it settled (empty errors skipped).
    pub fn failure(&self) -> Option<&str> {
        self.error
            .as_deref()
            .filter(|e| !self.loading && !e.is_empty())
    }
}

/// A slot answer's parse from the hub's reply. `None` is "no answer", as a
/// view would read a reply that is not the expected shape.
pub trait Reply: Sized {
    fn parse(reply: &Value) -> Option<Self>;
}

/// A [`RequestState`] read into a typed slot, as the controller would have
/// filled it (tests and fixtures build states this way).
impl<T: Reply> From<RequestState> for Slot<T> {
    fn from(state: RequestState) -> Self {
        Self {
            number: state.number,
            value: state
                .error
                .is_none()
                .then(|| T::parse(&state.value))
                .flatten()
                .map(Arc::new),
            request: Some(state.request),
            loading: state.loading,
            error: state.error,
        }
    }
}

/// A typed slot as the controller drives it, whatever its answer type.
pub trait AnySlot {
    fn status(&self) -> Option<Status<'_>>;
    /// A request starts: in flight, no error; the last answer stays only
    /// when `keep` (a re-read of the same thing).
    fn begin(&mut self, number: u64, request: Request, keep: bool);
    /// The request finished: parse its reply, or record why it failed.
    fn finish(&mut self, number: u64, request: Request, reply: &Value, error: Option<String>);
    /// Forget the slot (another session was selected).
    fn clear(&mut self);
    /// The connection dropped with the request in flight.
    fn lose(&mut self, error: &str);
    /// Hold `state` as it stands (tests and fixtures; see [`Slot::from`]).
    fn put(&mut self, state: RequestState);
}

impl<T: Reply + std::fmt::Debug> AnySlot for Slot<T> {
    fn status(&self) -> Option<Status<'_>> {
        Slot::status(self)
    }

    fn begin(&mut self, number: u64, request: Request, keep: bool) {
        self.number = number;
        self.request = Some(request);
        self.loading = true;
        self.error = None;
        if !keep {
            self.value = None;
        }
    }

    fn finish(&mut self, number: u64, request: Request, reply: &Value, error: Option<String>) {
        self.number = number;
        self.request = Some(request);
        self.loading = false;
        self.value = error
            .is_none()
            .then(|| T::parse(reply))
            .flatten()
            .map(Arc::new);
        self.error = error;
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    fn put(&mut self, state: RequestState) {
        *self = state.into();
    }

    fn lose(&mut self, error: &str) {
        if self.loading {
            self.loading = false;
            self.error = Some(error.to_owned());
        }
    }
}

/// `slot(key)` / `slot_mut(key)` for a slice's typed slots, from one
/// `"key" => field` list, so the controller can drive them by key.
#[macro_export]
macro_rules! typed_slots {
    ($state:ty { $($key:literal => $field:ident),* $(,)? }) => {
        impl $state {
            /// The keys of this slice's typed request slots.
            pub const SLOT_KEYS: &'static [&'static str] = &[$($key),*];

            /// The typed slot for request `key`, if this slice owns it.
            pub fn slot(&self, key: &str) -> Option<&dyn $crate::features::AnySlot> {
                match key {
                    $($key => Some(&self.$field),)*
                    _ => None,
                }
            }

            /// [`Self::slot`], to drive.
            pub fn slot_mut(&mut self, key: &str) -> Option<&mut dyn $crate::features::AnySlot> {
                match key {
                    $($key => Some(&mut self.$field),)*
                    _ => None,
                }
            }
        }
    };
}

/// Rows one `sessions.history` read asks for.
pub const HISTORY_PAGE: u32 = 200;

/// A `sessions.history` reply as the page holds it:
/// `{history: true, query, cursor, sessions, next}`. `None` for anything
/// that is not one (an `{ok:false}` result, a missing `sessions` array).
pub fn history_page(page: Value, query: &str, cursor: Option<&str>) -> Option<Value> {
    let sessions = page.get("sessions")?.as_array()?.clone();
    let next = page
        .get("next")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    Some(json!({
        "history": true,
        "query": query,
        "cursor": cursor,
        "sessions": sessions,
        "next": next,
    }))
}

/// A `sessionArchive` reply, checked to be the document shape (see
/// [`crate::wire::dto::session_sets::archive_set`]); the controller parses it on arrival.
fn archive_document(value: Value) -> Result<Value> {
    crate::wire::dto::session_sets::archive_set(&value)?;
    Ok(value)
}

/// A `sessionOpen` reply, checked like [`archive_document`]. Any other shape
/// (an older hub's `{ok:false}` answer) is refused, so it never reads as an
/// empty open set that would un-pause every session.
fn open_document(value: Value) -> Result<Value> {
    crate::wire::dto::session_sets::open_set(&value)?;
    Ok(value)
}

/// A `sessionSeen` reply, checked like [`archive_document`].
fn unseen_document(value: Value) -> Result<Value> {
    crate::wire::dto::session_sets::unseen_set(&value)?;
    Ok(value)
}

/// Notification transitions, never historical state inferred on initial connection.
pub fn attention_transition(old: &Session, new: &Session) -> Option<&'static str> {
    if new.approval.is_some() && new.approval != old.approval {
        Some("Approval needed")
    } else if new.questions.is_some() && new.questions != old.questions {
        Some("Your answer is needed")
    } else if matches!(
        old.mode_str(),
        "working" | "thinking" | "running" | "responding" | "tool" | "executing"
    ) && matches!(new.mode_str(), "idle" | "done" | "input")
    {
        Some("Work completed")
    } else {
        None
    }
}

/// Chunk long messages before display, so pagination never loses their beginning.
fn history_document(value: Value) -> Result<Value> {
    let snapshot: crate::conversation::transcript::ConversationSnapshot =
        serde_json::from_value(value)?;
    let first_seq = snapshot.first_seq;
    let mut transcript = crate::conversation::transcript::Transcript::default();
    for item in snapshot.items {
        transcript.append_history(item);
    }
    let mut rows = Vec::new();
    for row in &transcript.rows {
        if row.tool.is_none() && row.text.len() > crate::conversation::transcript::MAX_ROW_BYTES {
            let mut offset = 0;
            let mut part = 1;
            while offset < row.text.len() {
                let chunk = crate::conversation::presentation::head(&row.text[offset..], 32768);
                offset += chunk.len();
                rows.push(json!({"role":row.role,"text":chunk,"part":part,"continued":true,"timestamp":row.timestamp}));
                part += 1;
            }
        } else {
            rows.push(serde_json::to_value(&**row)?);
        }
    }
    for (ix, row) in rows.iter_mut().enumerate() {
        row["key"] = json!(ix);
    }
    Ok(json!({"rows":rows,"first_seq":first_seq}))
}

/// The installer records the release independently of Cargo's crate version.
pub fn installed_version() -> String {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|p| p.join("build-stamp.json")))
                // In a macOS app bundle, codesign treats everything in
                // Contents/MacOS as code, so the stamp sits in Resources.
                .map(|p| {
                    let bundled = p.parent().map(|d| d.join("../Resources/build-stamp.json"));
                    match bundled {
                        Some(b) if cfg!(target_os = "macos") && !p.exists() && b.exists() => b,
                        _ => p,
                    }
                })
                .and_then(|p| std::fs::read(p).ok())
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| v["version"].as_str().map(str::to_owned))
                .unwrap_or_else(|| format!("{} (development build)", env!("CARGO_PKG_VERSION")))
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ending_a_session_is_the_hubs_signal_and_never_superseded_by_another() {
        let end = Request::EndSession {
            session: "s1".into(),
        };
        assert_eq!(end.key(), "session-end");
        // Gated on the same bus method as "End session".
        assert_eq!(end.method(), Some("claude.signal"));
        assert_eq!(
            crate::controller::Action::Terminate.wire("s1"),
            (
                "claude.signal",
                json!({"sessionId":"s1","signal":"SIGTERM"})
            )
        );
    }

    #[test]
    fn hub_settings_read_missing_keys_as_the_hubs_defaults() {
        let read = hub_settings(&json!({}));
        assert_eq!(
            read,
            json!({
                "keepWarm": {
                    "enabled": false,
                    "providers": ["claude"],
                    "mode": "auto",
                    "intervalHours": 5.0,
                    "dailyAt": "08:00",
                },
                "artifactCleanup": {"enabled": true, "minAgeHours": 1.0, "worktreeRoot": ""},
                "fleetFullAccess": false,
                "managerProvider": "claude",
                "pollUsageOnBoot": true,
                "checkProviderOnStartup": true,
                "diagnose": {"provider": "", "claudeModel": ""},
            })
        );
        assert_eq!(
            hub_settings(&json!({"agents": {"diagnose": {"provider": " codex ",
                "models": {"claude": "haiku"}}}}))["diagnose"],
            json!({"provider": "codex", "claudeModel": "haiku"})
        );
        let set = hub_settings(&json!({
            "claude": {"keepWarm": {"enabled": true, "providers": ["claude", "codex"],
                "mode": "daily", "intervalHours": 3, "dailyAt": "06:30"}},
            "agents": {"artifactCleanup": {"enabled": "yes", "minAgeHours": 6},
                "fleetFullAccess": true, "managerProvider": " codex ",
                "checkProviderOnStartup": false},
            "usage": {"pollOnBoot": false},
        }));
        assert_eq!(set["keepWarm"]["providers"], json!(["claude", "codex"]));
        assert_eq!(set["keepWarm"]["intervalHours"], json!(3.0));
        // Anything but `true` turns the scheduler off, like the hub's policy.
        assert_eq!(set["artifactCleanup"]["enabled"], false);
        assert_eq!(set["managerProvider"], "codex");
        assert_eq!(set["pollUsageOnBoot"], false);
        assert_eq!(set["checkProviderOnStartup"], false);
        assert_eq!(
            hub_settings(&json!({"agents": {"managerProvider": "pi"}}))["managerProvider"],
            "claude"
        );
    }

    #[test]
    fn hub_change_patches_one_path_and_verifies_it_on_readback() {
        let change = HubChange::new("/claude/keepWarm/intervalHours", 8.0);
        assert_eq!(
            change.patch(),
            json!({"claude": {"keepWarm": {"intervalHours": 8.0}}})
        );
        assert!(change.kept(&json!({"claude": {"keepWarm": {"intervalHours": 8}}})));
        assert!(!change.kept(&json!({"claude": {"keepWarm": {"intervalHours": 5}}})));
        assert!(!change.kept(&json!({})));
        let providers = HubChange::new("/claude/keepWarm/providers", json!(["codex"]));
        assert!(providers.kept(&json!({"claude": {"keepWarm": {"providers": ["codex"]}}})));
        assert_eq!(shift_daily_at("08:30", 1), "09:30");
        assert_eq!(shift_daily_at("23:00", 1), "00:00");
        assert_eq!(shift_daily_at("00:15", -1), "23:15");
        assert_eq!(shift_daily_at("noon", 1), "09:00");
    }

    #[test]
    fn title_settings_apply_shared_defaults_and_resolve_the_effective_model() {
        let read = title_settings(&json!({}));
        assert_eq!(
            read,
            json!({"enabled":true,"provider":"","models":{},"legacyModel":""})
        );
        let settings = title_settings(&json!({"agents":{"autoTitle":{
            "enabled":false,"provider":" codex ","model":"haiku","models":{"codex":" gpt-5.4-mini "}}}}));
        assert_eq!(settings["enabled"], false);
        assert_eq!(settings["provider"], "codex");
        assert_eq!(
            effective_title_model(&settings, &Provider::Codex),
            "gpt-5.4-mini"
        );
        // Claude has no row: the legacy alias is what the hub uses.
        assert_eq!(effective_title_model(&settings, &Provider::Claude), "haiku");
        let legacy_codex = title_settings(&json!({"agents":{"autoTitle":{"model":"haiku"}}}));
        assert_eq!(effective_title_model(&legacy_codex, &Provider::Codex), "");
        assert!(title_model_serves(&Provider::Codex, "o4-mini"));
        assert!(title_model_serves(&Provider::Claude, "claude-haiku-4-5"));
        assert!(!title_model_serves(&Provider::Codex, "sonnet"));
    }

    #[test]
    fn title_changes_patch_one_field_and_verify_it_on_readback() {
        let model = TitleChange::Model {
            provider: "codex".into(),
            model: "gpt-5.4-mini".into(),
        };
        assert_eq!(
            model.patch(),
            json!({"agents":{"autoTitle":{"models":{"codex":"gpt-5.4-mini"},"model":"gpt-5.4-mini"}}})
        );
        // An id another harness would claim leaves the legacy field alone.
        let foreign = TitleChange::Model {
            provider: "codex".into(),
            model: "sonnet".into(),
        };
        assert_eq!(
            foreign.patch(),
            json!({"agents":{"autoTitle":{"models":{"codex":"sonnet"}}}})
        );
        assert_eq!(
            TitleChange::Provider(String::new()).patch(),
            json!({"agents":{"autoTitle":{"provider":""}}})
        );
        let saved =
            title_settings(&json!({"agents":{"autoTitle":{"models":{"codex":"gpt-5.4-mini"}}}}));
        assert!(model.kept(&saved));
        assert!(!foreign.kept(&saved));
        assert!(TitleChange::Enabled(true).kept(&saved));
        assert!(!TitleChange::Enabled(false).kept(&saved));
    }
    #[test]
    fn remote_requests_keep_reads_and_changes_apart() {
        assert_eq!(Request::Remote.key(), "remote");
        assert_eq!(
            Request::RemoteAction(crate::topology::remote::Action::Serve(true)).key(),
            "remote-action"
        );
    }
    #[test]
    fn attachments_are_bounded_and_typed() {
        assert!(validate_attachment("screen.PNG", 100).is_ok());
        assert!(validate_attachment("x.exe", 100).is_err());
        assert!(validate_attachment("x.png", MAX_ATTACHMENT_BYTES + 1).is_err());
        assert!(validate_attachment("x.pdf", 0).is_err());
    }
    #[test]
    fn attention_only_notifies_new_decisions_and_completed_work() {
        let old = Session {
            mode: Some("working".into()),
            ..Default::default()
        };
        let new = Session {
            mode: Some("idle".into()),
            ..Default::default()
        };
        assert_eq!(attention_transition(&old, &new), Some("Work completed"));
        assert_eq!(attention_transition(&new, &new), None);
        let approval = Session {
            approval: Some(json!({"tool":"Read"})),
            ..new
        };
        assert_eq!(
            attention_transition(&old, &approval),
            Some("Approval needed")
        );
        assert_eq!(attention_transition(&approval, &approval), None);
    }
    #[test]
    fn history_preserves_the_start_and_end_of_long_unicode_messages() {
        let text = format!("BEGIN{}END", "🐙".repeat(40000));
        let history = history_document(
            json!({"seq":7,"first_seq":1,"items":[{"kind":"assistant_text","text":text}]}),
        )
        .unwrap();
        let rows = history["rows"].as_array().unwrap();
        assert!(rows.len() > 4);
        let rebuilt = rows
            .iter()
            .map(|row| row["text"].as_str().unwrap())
            .collect::<String>();
        assert_eq!(rebuilt, text);
        assert!(
            rows.iter()
                .all(|row| row["text"].as_str().unwrap().len() <= 32 * 1024)
        );
    }
    #[test]
    fn history_keeps_large_tool_payloads_paired_and_lossless() {
        let input = "input".repeat(20000);
        let output = "output".repeat(20000);
        let history = history_document(json!({"seq":2,"first_seq":1,"items":[
            {"kind":"tool_use","id":"t","name":"Bash","input":{"command":input}},
            {"kind":"tool_result","tool_use_id":"t","content":output}
        ]}))
        .unwrap();
        assert_eq!(history["rows"].as_array().unwrap().len(), 1);
        assert_eq!(history["rows"][0]["tool"]["output"], output);
        let tool: crate::conversation::presentation::Tool =
            serde_json::from_value(history["rows"][0]["tool"].clone()).unwrap();
        assert_eq!(tool.value()["command"], input);
        assert!(!tool.clipped);
    }
    #[test]
    fn image_previews_are_decoded_and_resized_before_reaching_the_ui() {
        let (_, bytes) = encode_png(image::DynamicImage::new_rgb8(1280, 640)).unwrap();
        let preview=thumbnail(json!({"dataUrl":format!("data:image/png;base64,{}",base64::engine::general_purpose::STANDARD.encode(bytes))})).unwrap();
        assert_eq!(preview["width"], 640);
        assert_eq!(preview["height"], 320);
        assert!(thumbnail(json!({"dataUrl":"data:image/png;base64,bm90IGFuIGltYWdl"})).is_err());
    }
    #[test]
    fn viewer_images_keep_source_size_but_upload_a_bounded_png() {
        let encode = |w, h| {
            let (_, bytes) = encode_png(image::DynamicImage::new_rgb8(w, h)).unwrap();
            json!({"size":bytes.len(),"dataUrl":format!("data:image/png;base64,{}",base64::engine::general_purpose::STANDARD.encode(bytes))})
        };
        let decoded = |value: &Value| {
            let png = base64::engine::general_purpose::STANDARD
                .decode(value["png"].as_str().unwrap())
                .unwrap();
            image::load_from_memory(&png).unwrap()
        };
        let small = full_image(encode(300, 200)).unwrap();
        assert_eq!(
            (small["width"].as_u64(), small["height"].as_u64()),
            (Some(300), Some(200))
        );
        assert_eq!(decoded(&small).width(), 300);
        let large = full_image(encode(5120, 1280)).unwrap();
        assert_eq!(large["width"], 5120);
        let shown = decoded(&large);
        assert_eq!((shown.width(), shown.height()), (2560, 640));
        assert!(full_image(json!({"dataUrl":"data:image/png;base64,bm90IGFuIGltYWdl"})).is_err());
        assert!(full_image(json!({})).is_err());
    }
    #[test]
    fn clipboard_bitmaps_are_encoded_as_uploadable_png() {
        let image = image::DynamicImage::new_rgb8(2, 2);
        for (ext, format) in [
            ("bmp", image::ImageFormat::Bmp),
            ("tiff", image::ImageFormat::Tiff),
        ] {
            let mut bytes = std::io::Cursor::new(Vec::new());
            image.write_to(&mut bytes, format).unwrap();
            let (name, encoded) =
                normalize_clipboard(format!("Screenshot.{ext}"), bytes.get_ref()).unwrap();
            assert_eq!(name, "Screenshot.png");
            assert!(encoded.starts_with(b"\x89PNG"));
        }
    }
}
