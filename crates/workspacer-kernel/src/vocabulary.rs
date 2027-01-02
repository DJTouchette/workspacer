//! Bus method and event-topic names, generated from
//! `services/hub-rs/assets/hub-vocabulary.json`.
//!
//! GENERATED FILE, DO NOT EDIT. Regenerate with
//! `UPDATE_KERNEL_VOCABULARY=1 cargo test --test vocabulary` in `crates/workspacer-kernel`.

/// The `version` of the vocabulary file these consts come from.
pub const VOCABULARY_VERSION: u64 = 1;

/// Every bus method, in vocabulary order.
pub const ALL_METHODS: &[&str] = &[
    methods::AGENTS_DISPATCH_PREPARE,
    methods::AGENTS_DISPATCH_REPLAY,
    methods::ANALYTICS_RECENT,
    methods::ANALYTICS_SUMMARY,
    methods::FS_CWD,
    methods::BRAIN_INFO,
    methods::BRIEFS_APPEND,
    methods::BRIEFS_ARCHIVE,
    methods::BRIEFS_CHECK,
    methods::PROFILES_ADD,
    methods::PROFILES_LIST,
    methods::PROFILES_REMOVE,
    methods::PROFILES_UPDATE,
    methods::CONFIG_GET,
    methods::CONFIG_GET_PATH,
    methods::CONFIG_RELOAD,
    methods::CONFIG_SAVE,
    methods::APP_DIAGNOSE,
    methods::UI_DOWNLOAD_PROJECT_ICON,
    methods::UI_HTML_CARD_DIFF,
    methods::LAUNCH_PROVIDER_READINESS,
    methods::FEDERATION_PEERS,
    methods::FILES_RECEIVE_UPLOAD,
    methods::FILES_UPLOAD,
    methods::FLEET_DISPATCH_CAPABILITIES,
    methods::FLEET_DISPATCH_TARGETS,
    methods::FLEET_NOTIFY_WHEN,
    methods::FLEET_QUIESCENCE,
    methods::FLEET_REPORT_PROGRESS,
    methods::WORKFLOWS_REQUEST,
    methods::FS_LIST_DIR,
    methods::FS_LIST_ENTRIES,
    methods::FS_READ,
    methods::FS_READ_IMAGE,
    methods::FS_UNWATCH,
    methods::FS_WATCH,
    methods::FS_WRITE,
    methods::GIT_APPLY_LINES,
    methods::GIT_BRANCH_CHANGES,
    methods::GIT_BRANCH_DIFF,
    methods::GIT_COMMIT,
    methods::GIT_COMMIT_DIFF,
    methods::GIT_DIFF,
    methods::GIT_DISCARD,
    methods::GIT_INIT,
    methods::GIT_LOG,
    methods::GIT_NUMSTAT,
    methods::GIT_PUSH,
    methods::GIT_PULL,
    methods::GIT_FETCH,
    methods::GIT_UPDATE_DEFAULT,
    methods::WORKTREES_BASES,
    methods::WORKTREES_LIST,
    methods::WORKTREES_CHECK,
    methods::WORKTREES_RESTORE,
    methods::GIT_STAGE,
    methods::GIT_STATUS,
    methods::GIT_UNDO_DISCARD,
    methods::GIT_UNSTAGE,
    methods::HOSTS_RESOURCES,
    methods::JOBS_HISTORY,
    methods::JOBS_LIST,
    methods::JOBS_PROPOSE,
    methods::JOBS_REMOVE,
    methods::JOBS_RUN,
    methods::JOBS_UPSERT,
    methods::LAUNCH_FORK,
    methods::LAUNCH_CONTINUE_OUTSIDE,
    methods::LAUNCH_HANDOFF_AGENT_BRIEF,
    methods::LAUNCH_HANDOFF_BRIEF,
    methods::LAUNCH_HANDOFF_SUMMARY_BRIEF,
    methods::LAUNCH_MODELS,
    methods::LAUNCH_PREWARM,
    methods::LAUNCH_PROVIDERS,
    methods::LAUNCH_SPAWN,
    methods::LAYOUT_GET,
    methods::LAYOUT_SET,
    methods::LOOKOUT_ASK,
    methods::LOOKOUT_ASK_FORK,
    methods::LOOKOUT_BRIEFING,
    methods::LOOKOUT_CATCH_UP,
    methods::LOOKOUT_CLOSE,
    methods::LOOKOUT_FORGET,
    methods::LOOKOUT_JOB_REMOVE,
    methods::LOOKOUT_JOB_WRITE,
    methods::LOOKOUT_NOTE,
    methods::LOOKOUT_OPEN,
    methods::LOOKOUT_REACT,
    methods::LOOKOUT_RECALL,
    methods::LOOKOUT_RESUME,
    methods::LOOKOUT_SKILL_REMOVE,
    methods::LOOKOUT_SKILL_WRITE,
    methods::LOOKOUT_SKILLS,
    methods::LOOKOUT_STATUS,
    methods::LOOKOUT_TELL,
    methods::LOOKOUT_TRIAGE,
    methods::LIBRARY_LIST,
    methods::LIBRARY_REMOVE,
    methods::LIBRARY_SAVE,
    methods::MACHINE_POWER,
    methods::MACHINE_STOP,
    methods::NODES_LIST,
    methods::NODES_SLEEP,
    methods::NODES_WAKE,
    methods::NOTIFICATIONS_POST,
    methods::PLUGINS_TOOLS,
    methods::PROJECT_GROUPS_LIST,
    methods::PROJECT_GROUPS_REMOVE,
    methods::PROJECT_GROUPS_SAVE,
    methods::PROJECT_LINKS_MATRIX,
    methods::PROJECT_LINKS_LIST,
    methods::PROJECT_LINKS_REMOVE,
    methods::PROJECT_LINKS_SET,
    methods::PUSH_KEY,
    methods::PUSH_LIST,
    methods::PUSH_REVOKE,
    methods::PUSH_SUBSCRIBE,
    methods::PUSH_TEST,
    methods::QUEUE_CANCEL,
    methods::QUEUE_CONFIG,
    methods::QUEUE_LIST,
    methods::QUEUE_SET_CONFIG,
    methods::QUEUE_SUBMIT,
    methods::QUEUE_TARGETS,
    methods::REMOTE_PAIRING_INFO,
    methods::REMOTE_PAIRING_CODE,
    methods::REMOTE_SET_TICKET_APPROVALS,
    methods::REMOTE_SET_SITE_APPROVALS,
    methods::REMOTE_SET_SHARING,
    methods::REMOTE_TAILSCALE_INFO,
    methods::REMOTE_TAILSCALE_SERVE,
    methods::REMOTE_TOKEN_GET_OR_CREATE,
    methods::REMOTE_TOKEN_REVOKE,
    methods::REMOTE_TOKENS_LIST,
    methods::SEARCH_FILES,
    methods::SEARCH_PROJECT,
    methods::SESSION_ARCHIVE_GET,
    methods::SESSION_ARCHIVE_SET,
    methods::SESSION_ARCHIVE_SET_MANY,
    methods::SESSION_OPEN_CLEANUP,
    methods::SESSION_OPEN_GET,
    methods::SESSION_OPEN_SNOOZE_CLEANUP,
    methods::SESSION_READ_GET,
    methods::SESSION_READ_MARK,
    methods::SESSION_SEEN_GET,
    methods::SESSION_SEEN_MARK,
    methods::SESSION_TRIAGE_DONE,
    methods::SESSION_TRIAGE_DONE_MANY,
    methods::SESSION_TRIAGE_GET,
    methods::SESSION_TRIAGE_LATER,
    methods::SESSION_TRIAGE_PIN,
    methods::SESSION_TRIAGE_REORDER,
    methods::SESSION_TRIAGE_RESTORE,
    methods::SESSION_TRIAGE_RESTORE_MANY,
    methods::SESSION_TRIAGE_UNPIN,
    methods::SESSIONS_ANSWER,
    methods::SESSIONS_APPROVE,
    methods::SESSIONS_REACT,
    methods::SESSIONS_ATTACH_TERMINAL,
    methods::SESSIONS_CLEAR_GOAL,
    methods::SESSIONS_CLOSE,
    methods::SESSIONS_COMPACT,
    methods::SESSIONS_CONVERSATION,
    methods::LAYOUT_PRESETS_DELETE,
    methods::SESSIONS_DETACH_TERMINAL,
    methods::SESSIONS_GATE,
    methods::SESSIONS_KEPT,
    methods::LAYOUT_PRESETS_LIST,
    methods::LAYOUT_PRESETS_LOAD,
    methods::SESSIONS_MCP_RECONNECT,
    methods::SESSIONS_MCP_STATUS,
    methods::SESSIONS_ORPHANS,
    methods::SESSIONS_QUEUE_ADD,
    methods::SESSIONS_QUEUE_CLEAR,
    methods::SESSIONS_QUEUE_MOVE,
    methods::SESSIONS_QUEUE_REMOVE,
    methods::SESSIONS_QUEUE_RESUME,
    methods::SESSIONS_CONTINUE_AT_RESET,
    methods::SESSIONS_APPROVE_SAME,
    methods::SESSIONS_END_AND_RESUME,
    methods::SESSIONS_QUEUE_SEND_NOW,
    methods::SESSIONS_QUEUE_UPDATE,
    methods::SESSIONS_FORGET,
    methods::SESSIONS_HISTORY,
    methods::SESSIONS_SEARCH,
    methods::SESSIONS_FIND,
    methods::SESSIONS_CHANGED_FILES,
    methods::SESSIONS_RECENT,
    methods::SESSIONS_RENAME,
    methods::SESSIONS_REPARENT,
    methods::SESSIONS_REVERT,
    methods::SESSIONS_REVIEW,
    methods::SESSIONS_REWIND_FILES,
    methods::SESSIONS_CHECKPOINTS,
    methods::SESSIONS_TURN_DIFF,
    methods::SESSIONS_RESTORE_CHECKPOINT,
    methods::LAYOUT_PRESETS_SAVE,
    methods::SESSIONS_SEND_MESSAGE,
    methods::SESSIONS_FOR_DIRECTORY,
    methods::SESSIONS_OUTSIDE,
    methods::SESSIONS_CHAT_IMPORT,
    methods::SESSIONS_IMPORT_CHATS,
    methods::CHATS_RETENTION,
    methods::CHATS_RETENTION_PREVIEW,
    methods::CHATS_SET_RETENTION,
    methods::CHATS_BACKUP,
    methods::CHATS_IMPORT_BACKUP,
    methods::SESSIONS_SET_EFFORT,
    methods::SESSIONS_SET_FAST_MODE,
    methods::SESSIONS_SET_GOAL,
    methods::SESSIONS_SET_MODEL,
    methods::SESSIONS_SET_PERMISSION_MODE,
    methods::SESSIONS_SIGNAL,
    methods::SESSIONS_SNAPSHOT,
    methods::SESSIONS_SNAPSHOTS,
    methods::SESSIONS_SUBAGENT_CONVERSATION,
    methods::SESSIONS_TASK_OUTPUT,
    methods::SESSIONS_TASK_STOP,
    methods::SESSIONS_TERMINAL_INPUT,
    methods::SESSIONS_TERMINAL_KEEPALIVE,
    methods::SESSIONS_TERMINAL_RESIZE,
    methods::SESSIONS_TRANSCRIPT,
    methods::SESSIONS_WINDOWS_SANDBOX_SETUP,
    methods::SIDEBAR_CLEAR,
    methods::SIDEBAR_GET,
    methods::SIDEBAR_SET,
    methods::SIDEBAR_SETTINGS,
    methods::TERMINALS_CREATE,
    methods::TERMINALS_OPEN,
    methods::TERMINALS_RUN,
    methods::SESSIONS_SERVERS,
    methods::TERMINALS_SHELLS,
    methods::UI_ASSET,
    methods::USAGE_REPORT,
    methods::FEDERATION_RESUME_PEER,
    methods::FS_COMPARE_WRITE,
    methods::PR_COMMENT,
    methods::PR_RERUN_CHECK,
    methods::SESSIONS_LINK_PULL_REQUEST,
    methods::SESSIONS_REFERENCES,
    methods::SESSIONS_ATTACH_REFERENCE,
    methods::SESSIONS_DETACH_REFERENCE,
    methods::SESSIONS_SET_REFERENCE_NOTIFY,
    methods::PR_REPLY,
    methods::PR_RESOLVE,
    methods::PR_CREATE,
    methods::PR_DRAFT,
    methods::SESSIONS_UNLINK_PULL_REQUEST,
    methods::USAGE_REFRESH,
    methods::PR_DETECT,
    methods::PR_FOR_BRANCH,
    methods::PR_GET,
    methods::PR_PROVIDERS,
    methods::SESSIONS_PULL_REQUEST,
    methods::PR_THREADS,
    methods::PR_DIFF,
    methods::PR_CHECK_LOG,
    methods::PR_SEARCH,
    methods::PR_INBOX,
    methods::PR_SUBMIT_REVIEW,
    methods::PR_MERGE,
    methods::PR_MARK_READY,
    methods::TICKETS_PROVIDERS,
    methods::TICKETS_MINE,
    methods::TICKETS_SEARCH,
    methods::TICKETS_GET,
    methods::TICKETS_ATTACHMENT,
    methods::TICKETS_TRANSITIONS,
    methods::TICKETS_PROJECTS,
    methods::TICKETS_ISSUE_TYPES,
    methods::TICKETS_CREATE_FIELDS,
    methods::TICKETS_COMMENT,
    methods::TICKETS_TRANSITION,
    methods::TICKETS_CREATE,
    methods::TICKETS_PROPOSE,
    methods::TICKETS_OWN_PROPOSALS,
    methods::TICKETS_WITHDRAW_PROPOSAL,
    methods::TICKETS_PROPOSALS,
    methods::TICKETS_PROPOSAL_STATUS,
    methods::TICKETS_EDIT_PROPOSAL,
    methods::TICKETS_APPROVE_PROPOSAL,
    methods::TICKETS_REJECT_PROPOSAL,
    methods::TICKETS_RESOLVE_PROPOSAL,
    methods::FEDERATION_PEER_CONFIG,
    methods::FEDERATION_ADD_PEER,
    methods::FEDERATION_REMOVE_PEER,
    methods::BROWSER_OPEN,
    methods::BROWSER_SNAPSHOT,
    methods::BROWSER_ACT,
    methods::BROWSER_SCREENSHOT,
    methods::BROWSER_LOGS,
    methods::BROWSER_EVALUATE,
    methods::BROWSER_CLOSE,
    methods::BROWSER_LIST,
    methods::BROWSER_NAVIGATE,
    methods::BROWSER_WATCH,
    methods::BROWSER_UNWATCH,
    methods::BROWSER_INPUT,
    methods::BROWSER_PICK,
    methods::BROWSER_DECIDE_SITE,
    methods::BROWSER_FORGET_SITE,
    methods::BROWSER_END,
    methods::BROWSER_RECORDINGS,
    methods::BROWSER_RECORDING,
    methods::BROWSER_DELETE_RECORDINGS,
    methods::BOARDS_ADD_IMAGE,
    methods::BOARDS_PUBLISH,
    methods::BOARDS_READ,
    methods::BOARDS_OPEN,
    methods::BOARDS_DESIGN,
    methods::MEMORY_NOTE,
    methods::MEMORY_RECALL,
    methods::MEMORY_FORGET,
    methods::MEMORY_LIST,
    methods::MOVES_LOOK,
    methods::MOVES_BRIEF,
    methods::MOVES_PACK,
    methods::MOVES_READ,
    methods::MOVES_RELEASE,
    methods::MOVES_DROP,
    methods::MOVES_FOLDERS,
    methods::MOVES_HAVE,
    methods::MOVES_RECEIVE,
    methods::MOVES_WRITE,
    methods::MOVES_UNPACK,
    methods::MOVES_START,
    methods::MOVES_DISCARD,
    methods::SESSIONS_MOVE_CHECK,
    methods::SESSIONS_MOVE,
    methods::SESSIONS_MOVES,
    methods::SESSIONS_MOVE_RESUME,
    methods::SESSIONS_MOVE_CANCEL,
];

/// Every event topic pattern, verbatim and in vocabulary order. A
/// trailing `*` matches any suffix.
pub const ALL_TOPICS: &[&str] = &[
    "agent.dispatch.failed",
    "agent.dispatch.opened",
    "agent.dispatch.registered",
    "agent.dispatch.update",
    "command.focus_agent",
    "command.open_guide",
    "command.open_pane",
    "command.open_plugin",
    "command.open_spawn_dialog",
    "command.run_action",
    "facade.openTerminal",
    "fs.changed",
    "hosts.resources",
    "hub.peer.connected",
    "hub.peer.disconnected",
    "layout.changed",
    "library.changed",
    "node.state_changed",
    "notifications.posted",
    "plugin.install.progress",
    "plugin.loaded",
    "plugin.log",
    "plugin.settings.changed",
    "plugin.unloaded",
    "projectGroups.changed",
    "projectLinks.changed",
    "pty.bytes.*",
    "pty.desync",
    "pty.exit",
    "queue.changed",
    "jobs.changed",
    "sessionArchive.changed",
    "sessionOpen.changed",
    "sessionRead.changed",
    "sessionSeen.changed",
    "sidebar.changed",
    "sidebar.settingsChanged",
    "tickets.proposalsChanged",
    "config.changed",
    "lookout.changed",
    "sessionTriage.changed",
    "sessions.conversation.*",
    "sessions.moves.changed",
    "sessions.snapshot",
    "sessions.statusline",
    "sidecar.*",
    "workflow.agent.finished",
    "workflow.completed",
    "workflow.failed",
    "workflow.started",
    "launch.progress",
    "browser.changed",
    "browser.frame.*",
    "browser.recordingsChanged",
];

/// Bus method names (`namespace.verb`).
pub mod methods {
    /// `agents.dispatchPrepare`
    pub const AGENTS_DISPATCH_PREPARE: &str = "agents.dispatchPrepare";
    /// `agents.dispatchReplay`
    pub const AGENTS_DISPATCH_REPLAY: &str = "agents.dispatchReplay";
    /// `analytics.recent`
    pub const ANALYTICS_RECENT: &str = "analytics.recent";
    /// `analytics.summary`
    pub const ANALYTICS_SUMMARY: &str = "analytics.summary";
    /// `fs.cwd`
    pub const FS_CWD: &str = "fs.cwd";
    /// `brain.info`
    pub const BRAIN_INFO: &str = "brain.info";
    /// `briefs.append`
    pub const BRIEFS_APPEND: &str = "briefs.append";
    /// `briefs.archive`
    pub const BRIEFS_ARCHIVE: &str = "briefs.archive";
    /// `briefs.check`
    pub const BRIEFS_CHECK: &str = "briefs.check";
    /// `profiles.add`
    pub const PROFILES_ADD: &str = "profiles.add";
    /// `profiles.list`
    pub const PROFILES_LIST: &str = "profiles.list";
    /// `profiles.remove`
    pub const PROFILES_REMOVE: &str = "profiles.remove";
    /// `profiles.update`
    pub const PROFILES_UPDATE: &str = "profiles.update";
    /// `config.get`
    pub const CONFIG_GET: &str = "config.get";
    /// `config.getPath`
    pub const CONFIG_GET_PATH: &str = "config.getPath";
    /// `config.reload`
    pub const CONFIG_RELOAD: &str = "config.reload";
    /// `config.save`
    pub const CONFIG_SAVE: &str = "config.save";
    /// `app.diagnose`
    pub const APP_DIAGNOSE: &str = "app.diagnose";
    /// `ui.downloadProjectIcon`
    pub const UI_DOWNLOAD_PROJECT_ICON: &str = "ui.downloadProjectIcon";
    /// `ui.htmlCardDiff`
    pub const UI_HTML_CARD_DIFF: &str = "ui.htmlCardDiff";
    /// `launch.providerReadiness`
    pub const LAUNCH_PROVIDER_READINESS: &str = "launch.providerReadiness";
    /// `federation.peers`
    pub const FEDERATION_PEERS: &str = "federation.peers";
    /// `files.receiveUpload`
    pub const FILES_RECEIVE_UPLOAD: &str = "files.receiveUpload";
    /// `files.upload`
    pub const FILES_UPLOAD: &str = "files.upload";
    /// `fleet.dispatchCapabilities`
    pub const FLEET_DISPATCH_CAPABILITIES: &str = "fleet.dispatchCapabilities";
    /// `fleet.dispatchTargets`
    pub const FLEET_DISPATCH_TARGETS: &str = "fleet.dispatchTargets";
    /// `fleet.notifyWhen`
    pub const FLEET_NOTIFY_WHEN: &str = "fleet.notifyWhen";
    /// `fleet.quiescence`
    pub const FLEET_QUIESCENCE: &str = "fleet.quiescence";
    /// `fleet.reportProgress`
    pub const FLEET_REPORT_PROGRESS: &str = "fleet.reportProgress";
    /// `workflows.request`
    pub const WORKFLOWS_REQUEST: &str = "workflows.request";
    /// `fs.listDir`
    pub const FS_LIST_DIR: &str = "fs.listDir";
    /// `fs.listEntries`
    pub const FS_LIST_ENTRIES: &str = "fs.listEntries";
    /// `fs.read`
    pub const FS_READ: &str = "fs.read";
    /// `fs.readImage`
    pub const FS_READ_IMAGE: &str = "fs.readImage";
    /// `fs.unwatch`
    pub const FS_UNWATCH: &str = "fs.unwatch";
    /// `fs.watch`
    pub const FS_WATCH: &str = "fs.watch";
    /// `fs.write`
    pub const FS_WRITE: &str = "fs.write";
    /// `git.applyLines`
    pub const GIT_APPLY_LINES: &str = "git.applyLines";
    /// `git.branchChanges`
    pub const GIT_BRANCH_CHANGES: &str = "git.branchChanges";
    /// `git.branchDiff`
    pub const GIT_BRANCH_DIFF: &str = "git.branchDiff";
    /// `git.commit`
    pub const GIT_COMMIT: &str = "git.commit";
    /// `git.commitDiff`
    pub const GIT_COMMIT_DIFF: &str = "git.commitDiff";
    /// `git.diff`
    pub const GIT_DIFF: &str = "git.diff";
    /// `git.discard`
    pub const GIT_DISCARD: &str = "git.discard";
    /// `git.init`
    pub const GIT_INIT: &str = "git.init";
    /// `git.log`
    pub const GIT_LOG: &str = "git.log";
    /// `git.numstat`
    pub const GIT_NUMSTAT: &str = "git.numstat";
    /// `git.push`
    pub const GIT_PUSH: &str = "git.push";
    /// `git.pull`
    pub const GIT_PULL: &str = "git.pull";
    /// `git.fetch`
    pub const GIT_FETCH: &str = "git.fetch";
    /// `git.updateDefault`
    pub const GIT_UPDATE_DEFAULT: &str = "git.updateDefault";
    /// `worktrees.bases`
    pub const WORKTREES_BASES: &str = "worktrees.bases";
    /// `worktrees.list`
    pub const WORKTREES_LIST: &str = "worktrees.list";
    /// `worktrees.check`
    pub const WORKTREES_CHECK: &str = "worktrees.check";
    /// `worktrees.restore`
    pub const WORKTREES_RESTORE: &str = "worktrees.restore";
    /// `git.stage`
    pub const GIT_STAGE: &str = "git.stage";
    /// `git.status`
    pub const GIT_STATUS: &str = "git.status";
    /// `git.undoDiscard`
    pub const GIT_UNDO_DISCARD: &str = "git.undoDiscard";
    /// `git.unstage`
    pub const GIT_UNSTAGE: &str = "git.unstage";
    /// `hosts.resources`
    pub const HOSTS_RESOURCES: &str = "hosts.resources";
    /// `jobs.history`
    pub const JOBS_HISTORY: &str = "jobs.history";
    /// `jobs.list`
    pub const JOBS_LIST: &str = "jobs.list";
    /// `jobs.propose`
    pub const JOBS_PROPOSE: &str = "jobs.propose";
    /// `jobs.remove`
    pub const JOBS_REMOVE: &str = "jobs.remove";
    /// `jobs.run`
    pub const JOBS_RUN: &str = "jobs.run";
    /// `jobs.upsert`
    pub const JOBS_UPSERT: &str = "jobs.upsert";
    /// `launch.fork`
    pub const LAUNCH_FORK: &str = "launch.fork";
    /// `launch.continueOutside`
    pub const LAUNCH_CONTINUE_OUTSIDE: &str = "launch.continueOutside";
    /// `launch.handoffAgentBrief`
    pub const LAUNCH_HANDOFF_AGENT_BRIEF: &str = "launch.handoffAgentBrief";
    /// `launch.handoffBrief`
    pub const LAUNCH_HANDOFF_BRIEF: &str = "launch.handoffBrief";
    /// `launch.handoffSummaryBrief`
    pub const LAUNCH_HANDOFF_SUMMARY_BRIEF: &str = "launch.handoffSummaryBrief";
    /// `launch.models`
    pub const LAUNCH_MODELS: &str = "launch.models";
    /// `launch.prewarm`
    pub const LAUNCH_PREWARM: &str = "launch.prewarm";
    /// `launch.providers`
    pub const LAUNCH_PROVIDERS: &str = "launch.providers";
    /// `launch.spawn`
    pub const LAUNCH_SPAWN: &str = "launch.spawn";
    /// `layout.get`
    pub const LAYOUT_GET: &str = "layout.get";
    /// `layout.set`
    pub const LAYOUT_SET: &str = "layout.set";
    /// `lookout.ask`
    pub const LOOKOUT_ASK: &str = "lookout.ask";
    /// `lookout.askFork`
    pub const LOOKOUT_ASK_FORK: &str = "lookout.askFork";
    /// `lookout.briefing`
    pub const LOOKOUT_BRIEFING: &str = "lookout.briefing";
    /// `lookout.catchUp`
    pub const LOOKOUT_CATCH_UP: &str = "lookout.catchUp";
    /// `lookout.close`
    pub const LOOKOUT_CLOSE: &str = "lookout.close";
    /// `lookout.forget`
    pub const LOOKOUT_FORGET: &str = "lookout.forget";
    /// `lookout.jobRemove`
    pub const LOOKOUT_JOB_REMOVE: &str = "lookout.jobRemove";
    /// `lookout.jobWrite`
    pub const LOOKOUT_JOB_WRITE: &str = "lookout.jobWrite";
    /// `lookout.note`
    pub const LOOKOUT_NOTE: &str = "lookout.note";
    /// `lookout.open`
    pub const LOOKOUT_OPEN: &str = "lookout.open";
    /// `lookout.react`
    pub const LOOKOUT_REACT: &str = "lookout.react";
    /// `lookout.recall`
    pub const LOOKOUT_RECALL: &str = "lookout.recall";
    /// `lookout.resume`
    pub const LOOKOUT_RESUME: &str = "lookout.resume";
    /// `lookout.skillRemove`
    pub const LOOKOUT_SKILL_REMOVE: &str = "lookout.skillRemove";
    /// `lookout.skillWrite`
    pub const LOOKOUT_SKILL_WRITE: &str = "lookout.skillWrite";
    /// `lookout.skills`
    pub const LOOKOUT_SKILLS: &str = "lookout.skills";
    /// `lookout.status`
    pub const LOOKOUT_STATUS: &str = "lookout.status";
    /// `lookout.tell`
    pub const LOOKOUT_TELL: &str = "lookout.tell";
    /// `lookout.triage`
    pub const LOOKOUT_TRIAGE: &str = "lookout.triage";
    /// `library.list`
    pub const LIBRARY_LIST: &str = "library.list";
    /// `library.remove`
    pub const LIBRARY_REMOVE: &str = "library.remove";
    /// `library.save`
    pub const LIBRARY_SAVE: &str = "library.save";
    /// `machine.power`
    pub const MACHINE_POWER: &str = "machine.power";
    /// `machine.stop`
    pub const MACHINE_STOP: &str = "machine.stop";
    /// `nodes.list`
    pub const NODES_LIST: &str = "nodes.list";
    /// `nodes.sleep`
    pub const NODES_SLEEP: &str = "nodes.sleep";
    /// `nodes.wake`
    pub const NODES_WAKE: &str = "nodes.wake";
    /// `notifications.post`
    pub const NOTIFICATIONS_POST: &str = "notifications.post";
    /// `plugins.tools`
    pub const PLUGINS_TOOLS: &str = "plugins.tools";
    /// `projectGroups.list`
    pub const PROJECT_GROUPS_LIST: &str = "projectGroups.list";
    /// `projectGroups.remove`
    pub const PROJECT_GROUPS_REMOVE: &str = "projectGroups.remove";
    /// `projectGroups.save`
    pub const PROJECT_GROUPS_SAVE: &str = "projectGroups.save";
    /// `projectLinks.matrix`
    pub const PROJECT_LINKS_MATRIX: &str = "projectLinks.matrix";
    /// `projectLinks.list`
    pub const PROJECT_LINKS_LIST: &str = "projectLinks.list";
    /// `projectLinks.remove`
    pub const PROJECT_LINKS_REMOVE: &str = "projectLinks.remove";
    /// `projectLinks.set`
    pub const PROJECT_LINKS_SET: &str = "projectLinks.set";
    /// `push.key`
    pub const PUSH_KEY: &str = "push.key";
    /// `push.list`
    pub const PUSH_LIST: &str = "push.list";
    /// `push.revoke`
    pub const PUSH_REVOKE: &str = "push.revoke";
    /// `push.subscribe`
    pub const PUSH_SUBSCRIBE: &str = "push.subscribe";
    /// `push.test`
    pub const PUSH_TEST: &str = "push.test";
    /// `queue.cancel`
    pub const QUEUE_CANCEL: &str = "queue.cancel";
    /// `queue.config`
    pub const QUEUE_CONFIG: &str = "queue.config";
    /// `queue.list`
    pub const QUEUE_LIST: &str = "queue.list";
    /// `queue.setConfig`
    pub const QUEUE_SET_CONFIG: &str = "queue.setConfig";
    /// `queue.submit`
    pub const QUEUE_SUBMIT: &str = "queue.submit";
    /// `queue.targets`
    pub const QUEUE_TARGETS: &str = "queue.targets";
    /// `remote.pairingInfo`
    pub const REMOTE_PAIRING_INFO: &str = "remote.pairingInfo";
    /// `remote.pairingCode`
    pub const REMOTE_PAIRING_CODE: &str = "remote.pairingCode";
    /// `remote.setTicketApprovals`
    pub const REMOTE_SET_TICKET_APPROVALS: &str = "remote.setTicketApprovals";
    /// `remote.setSiteApprovals`
    pub const REMOTE_SET_SITE_APPROVALS: &str = "remote.setSiteApprovals";
    /// `remote.setSharing`
    pub const REMOTE_SET_SHARING: &str = "remote.setSharing";
    /// `remote.tailscaleInfo`
    pub const REMOTE_TAILSCALE_INFO: &str = "remote.tailscaleInfo";
    /// `remote.tailscaleServe`
    pub const REMOTE_TAILSCALE_SERVE: &str = "remote.tailscaleServe";
    /// `remote.tokenGetOrCreate`
    pub const REMOTE_TOKEN_GET_OR_CREATE: &str = "remote.tokenGetOrCreate";
    /// `remote.tokenRevoke`
    pub const REMOTE_TOKEN_REVOKE: &str = "remote.tokenRevoke";
    /// `remote.tokensList`
    pub const REMOTE_TOKENS_LIST: &str = "remote.tokensList";
    /// `search.files`
    pub const SEARCH_FILES: &str = "search.files";
    /// `search.project`
    pub const SEARCH_PROJECT: &str = "search.project";
    /// `sessionArchive.get`
    pub const SESSION_ARCHIVE_GET: &str = "sessionArchive.get";
    /// `sessionArchive.set`
    pub const SESSION_ARCHIVE_SET: &str = "sessionArchive.set";
    /// `sessionArchive.setMany`
    pub const SESSION_ARCHIVE_SET_MANY: &str = "sessionArchive.setMany";
    /// `sessionOpen.cleanup`
    pub const SESSION_OPEN_CLEANUP: &str = "sessionOpen.cleanup";
    /// `sessionOpen.get`
    pub const SESSION_OPEN_GET: &str = "sessionOpen.get";
    /// `sessionOpen.snoozeCleanup`
    pub const SESSION_OPEN_SNOOZE_CLEANUP: &str = "sessionOpen.snoozeCleanup";
    /// `sessionRead.get`
    pub const SESSION_READ_GET: &str = "sessionRead.get";
    /// `sessionRead.mark`
    pub const SESSION_READ_MARK: &str = "sessionRead.mark";
    /// `sessionSeen.get`
    pub const SESSION_SEEN_GET: &str = "sessionSeen.get";
    /// `sessionSeen.mark`
    pub const SESSION_SEEN_MARK: &str = "sessionSeen.mark";
    /// `sessionTriage.done`
    pub const SESSION_TRIAGE_DONE: &str = "sessionTriage.done";
    /// `sessionTriage.doneMany`
    pub const SESSION_TRIAGE_DONE_MANY: &str = "sessionTriage.doneMany";
    /// `sessionTriage.get`
    pub const SESSION_TRIAGE_GET: &str = "sessionTriage.get";
    /// `sessionTriage.later`
    pub const SESSION_TRIAGE_LATER: &str = "sessionTriage.later";
    /// `sessionTriage.pin`
    pub const SESSION_TRIAGE_PIN: &str = "sessionTriage.pin";
    /// `sessionTriage.reorder`
    pub const SESSION_TRIAGE_REORDER: &str = "sessionTriage.reorder";
    /// `sessionTriage.restore`
    pub const SESSION_TRIAGE_RESTORE: &str = "sessionTriage.restore";
    /// `sessionTriage.restoreMany`
    pub const SESSION_TRIAGE_RESTORE_MANY: &str = "sessionTriage.restoreMany";
    /// `sessionTriage.unpin`
    pub const SESSION_TRIAGE_UNPIN: &str = "sessionTriage.unpin";
    /// `sessions.answer`
    pub const SESSIONS_ANSWER: &str = "sessions.answer";
    /// `sessions.approve`
    pub const SESSIONS_APPROVE: &str = "sessions.approve";
    /// `sessions.react`
    pub const SESSIONS_REACT: &str = "sessions.react";
    /// `sessions.attachTerminal`
    pub const SESSIONS_ATTACH_TERMINAL: &str = "sessions.attachTerminal";
    /// `sessions.clearGoal`
    pub const SESSIONS_CLEAR_GOAL: &str = "sessions.clearGoal";
    /// `sessions.close`
    pub const SESSIONS_CLOSE: &str = "sessions.close";
    /// `sessions.compact`
    pub const SESSIONS_COMPACT: &str = "sessions.compact";
    /// `sessions.conversation`
    pub const SESSIONS_CONVERSATION: &str = "sessions.conversation";
    /// `layoutPresets.delete`
    pub const LAYOUT_PRESETS_DELETE: &str = "layoutPresets.delete";
    /// `sessions.detachTerminal`
    pub const SESSIONS_DETACH_TERMINAL: &str = "sessions.detachTerminal";
    /// `sessions.gate`
    pub const SESSIONS_GATE: &str = "sessions.gate";
    /// `sessions.kept`
    pub const SESSIONS_KEPT: &str = "sessions.kept";
    /// `layoutPresets.list`
    pub const LAYOUT_PRESETS_LIST: &str = "layoutPresets.list";
    /// `layoutPresets.load`
    pub const LAYOUT_PRESETS_LOAD: &str = "layoutPresets.load";
    /// `sessions.mcpReconnect`
    pub const SESSIONS_MCP_RECONNECT: &str = "sessions.mcpReconnect";
    /// `sessions.mcpStatus`
    pub const SESSIONS_MCP_STATUS: &str = "sessions.mcpStatus";
    /// `sessions.orphans`
    pub const SESSIONS_ORPHANS: &str = "sessions.orphans";
    /// `sessions.queueAdd`
    pub const SESSIONS_QUEUE_ADD: &str = "sessions.queueAdd";
    /// `sessions.queueClear`
    pub const SESSIONS_QUEUE_CLEAR: &str = "sessions.queueClear";
    /// `sessions.queueMove`
    pub const SESSIONS_QUEUE_MOVE: &str = "sessions.queueMove";
    /// `sessions.queueRemove`
    pub const SESSIONS_QUEUE_REMOVE: &str = "sessions.queueRemove";
    /// `sessions.queueResume`
    pub const SESSIONS_QUEUE_RESUME: &str = "sessions.queueResume";
    /// `sessions.continueAtReset`
    pub const SESSIONS_CONTINUE_AT_RESET: &str = "sessions.continueAtReset";
    /// `sessions.approveSame`
    pub const SESSIONS_APPROVE_SAME: &str = "sessions.approveSame";
    /// `sessions.endAndResume`
    pub const SESSIONS_END_AND_RESUME: &str = "sessions.endAndResume";
    /// `sessions.queueSendNow`
    pub const SESSIONS_QUEUE_SEND_NOW: &str = "sessions.queueSendNow";
    /// `sessions.queueUpdate`
    pub const SESSIONS_QUEUE_UPDATE: &str = "sessions.queueUpdate";
    /// `sessions.forget`
    pub const SESSIONS_FORGET: &str = "sessions.forget";
    /// `sessions.history`
    pub const SESSIONS_HISTORY: &str = "sessions.history";
    /// `sessions.search`
    pub const SESSIONS_SEARCH: &str = "sessions.search";
    /// `sessions.find`
    pub const SESSIONS_FIND: &str = "sessions.find";
    /// `sessions.changedFiles`
    pub const SESSIONS_CHANGED_FILES: &str = "sessions.changedFiles";
    /// `sessions.recent`
    pub const SESSIONS_RECENT: &str = "sessions.recent";
    /// `sessions.rename`
    pub const SESSIONS_RENAME: &str = "sessions.rename";
    /// `sessions.reparent`
    pub const SESSIONS_REPARENT: &str = "sessions.reparent";
    /// `sessions.revert`
    pub const SESSIONS_REVERT: &str = "sessions.revert";
    /// `sessions.review`
    pub const SESSIONS_REVIEW: &str = "sessions.review";
    /// `sessions.rewindFiles`
    pub const SESSIONS_REWIND_FILES: &str = "sessions.rewindFiles";
    /// `sessions.checkpoints`
    pub const SESSIONS_CHECKPOINTS: &str = "sessions.checkpoints";
    /// `sessions.turnDiff`
    pub const SESSIONS_TURN_DIFF: &str = "sessions.turnDiff";
    /// `sessions.restoreCheckpoint`
    pub const SESSIONS_RESTORE_CHECKPOINT: &str = "sessions.restoreCheckpoint";
    /// `layoutPresets.save`
    pub const LAYOUT_PRESETS_SAVE: &str = "layoutPresets.save";
    /// `sessions.sendMessage`
    pub const SESSIONS_SEND_MESSAGE: &str = "sessions.sendMessage";
    /// `sessions.forDirectory`
    pub const SESSIONS_FOR_DIRECTORY: &str = "sessions.forDirectory";
    /// `sessions.outside`
    pub const SESSIONS_OUTSIDE: &str = "sessions.outside";
    /// `sessions.chatImport`
    pub const SESSIONS_CHAT_IMPORT: &str = "sessions.chatImport";
    /// `sessions.importChats`
    pub const SESSIONS_IMPORT_CHATS: &str = "sessions.importChats";
    /// `chats.retention`
    pub const CHATS_RETENTION: &str = "chats.retention";
    /// `chats.retentionPreview`
    pub const CHATS_RETENTION_PREVIEW: &str = "chats.retentionPreview";
    /// `chats.setRetention`
    pub const CHATS_SET_RETENTION: &str = "chats.setRetention";
    /// `chats.backup`
    pub const CHATS_BACKUP: &str = "chats.backup";
    /// `chats.importBackup`
    pub const CHATS_IMPORT_BACKUP: &str = "chats.importBackup";
    /// `sessions.setEffort`
    pub const SESSIONS_SET_EFFORT: &str = "sessions.setEffort";
    /// `sessions.setFastMode`
    pub const SESSIONS_SET_FAST_MODE: &str = "sessions.setFastMode";
    /// `sessions.setGoal`
    pub const SESSIONS_SET_GOAL: &str = "sessions.setGoal";
    /// `sessions.setModel`
    pub const SESSIONS_SET_MODEL: &str = "sessions.setModel";
    /// `sessions.setPermissionMode`
    pub const SESSIONS_SET_PERMISSION_MODE: &str = "sessions.setPermissionMode";
    /// `sessions.signal`
    pub const SESSIONS_SIGNAL: &str = "sessions.signal";
    /// `sessions.snapshot`
    pub const SESSIONS_SNAPSHOT: &str = "sessions.snapshot";
    /// `sessions.snapshots`
    pub const SESSIONS_SNAPSHOTS: &str = "sessions.snapshots";
    /// `sessions.subagentConversation`
    pub const SESSIONS_SUBAGENT_CONVERSATION: &str = "sessions.subagentConversation";
    /// `sessions.taskOutput`
    pub const SESSIONS_TASK_OUTPUT: &str = "sessions.taskOutput";
    /// `sessions.taskStop`
    pub const SESSIONS_TASK_STOP: &str = "sessions.taskStop";
    /// `sessions.terminalInput`
    pub const SESSIONS_TERMINAL_INPUT: &str = "sessions.terminalInput";
    /// `sessions.terminalKeepalive`
    pub const SESSIONS_TERMINAL_KEEPALIVE: &str = "sessions.terminalKeepalive";
    /// `sessions.terminalResize`
    pub const SESSIONS_TERMINAL_RESIZE: &str = "sessions.terminalResize";
    /// `sessions.transcript`
    pub const SESSIONS_TRANSCRIPT: &str = "sessions.transcript";
    /// `sessions.windowsSandboxSetup`
    pub const SESSIONS_WINDOWS_SANDBOX_SETUP: &str = "sessions.windowsSandboxSetup";
    /// `sidebar.clear`
    pub const SIDEBAR_CLEAR: &str = "sidebar.clear";
    /// `sidebar.get`
    pub const SIDEBAR_GET: &str = "sidebar.get";
    /// `sidebar.set`
    pub const SIDEBAR_SET: &str = "sidebar.set";
    /// `sidebar.settings`
    pub const SIDEBAR_SETTINGS: &str = "sidebar.settings";
    /// `terminals.create`
    pub const TERMINALS_CREATE: &str = "terminals.create";
    /// `terminals.open`
    pub const TERMINALS_OPEN: &str = "terminals.open";
    /// `terminals.run`
    pub const TERMINALS_RUN: &str = "terminals.run";
    /// `sessions.servers`
    pub const SESSIONS_SERVERS: &str = "sessions.servers";
    /// `terminals.shells`
    pub const TERMINALS_SHELLS: &str = "terminals.shells";
    /// `ui.asset`
    pub const UI_ASSET: &str = "ui.asset";
    /// `usage.report`
    pub const USAGE_REPORT: &str = "usage.report";
    /// `federation.resumePeer`
    pub const FEDERATION_RESUME_PEER: &str = "federation.resumePeer";
    /// `fs.compareWrite`
    pub const FS_COMPARE_WRITE: &str = "fs.compareWrite";
    /// `pr.comment`
    pub const PR_COMMENT: &str = "pr.comment";
    /// `pr.rerunCheck`
    pub const PR_RERUN_CHECK: &str = "pr.rerunCheck";
    /// `sessions.linkPullRequest`
    pub const SESSIONS_LINK_PULL_REQUEST: &str = "sessions.linkPullRequest";
    /// `sessions.references`
    pub const SESSIONS_REFERENCES: &str = "sessions.references";
    /// `sessions.attachReference`
    pub const SESSIONS_ATTACH_REFERENCE: &str = "sessions.attachReference";
    /// `sessions.detachReference`
    pub const SESSIONS_DETACH_REFERENCE: &str = "sessions.detachReference";
    /// `sessions.setReferenceNotify`
    pub const SESSIONS_SET_REFERENCE_NOTIFY: &str = "sessions.setReferenceNotify";
    /// `pr.reply`
    pub const PR_REPLY: &str = "pr.reply";
    /// `pr.resolve`
    pub const PR_RESOLVE: &str = "pr.resolve";
    /// `pr.create`
    pub const PR_CREATE: &str = "pr.create";
    /// `pr.draft`
    pub const PR_DRAFT: &str = "pr.draft";
    /// `sessions.unlinkPullRequest`
    pub const SESSIONS_UNLINK_PULL_REQUEST: &str = "sessions.unlinkPullRequest";
    /// `usage.refresh`
    pub const USAGE_REFRESH: &str = "usage.refresh";
    /// `pr.detect`
    pub const PR_DETECT: &str = "pr.detect";
    /// `pr.forBranch`
    pub const PR_FOR_BRANCH: &str = "pr.forBranch";
    /// `pr.get`
    pub const PR_GET: &str = "pr.get";
    /// `pr.providers`
    pub const PR_PROVIDERS: &str = "pr.providers";
    /// `sessions.pullRequest`
    pub const SESSIONS_PULL_REQUEST: &str = "sessions.pullRequest";
    /// `pr.threads`
    pub const PR_THREADS: &str = "pr.threads";
    /// `pr.diff`
    pub const PR_DIFF: &str = "pr.diff";
    /// `pr.checkLog`
    pub const PR_CHECK_LOG: &str = "pr.checkLog";
    /// `pr.search`
    pub const PR_SEARCH: &str = "pr.search";
    /// `pr.inbox`
    pub const PR_INBOX: &str = "pr.inbox";
    /// `pr.submitReview`
    pub const PR_SUBMIT_REVIEW: &str = "pr.submitReview";
    /// `pr.merge`
    pub const PR_MERGE: &str = "pr.merge";
    /// `pr.markReady`
    pub const PR_MARK_READY: &str = "pr.markReady";
    /// `tickets.providers`
    pub const TICKETS_PROVIDERS: &str = "tickets.providers";
    /// `tickets.mine`
    pub const TICKETS_MINE: &str = "tickets.mine";
    /// `tickets.search`
    pub const TICKETS_SEARCH: &str = "tickets.search";
    /// `tickets.get`
    pub const TICKETS_GET: &str = "tickets.get";
    /// `tickets.attachment`
    pub const TICKETS_ATTACHMENT: &str = "tickets.attachment";
    /// `tickets.transitions`
    pub const TICKETS_TRANSITIONS: &str = "tickets.transitions";
    /// `tickets.projects`
    pub const TICKETS_PROJECTS: &str = "tickets.projects";
    /// `tickets.issueTypes`
    pub const TICKETS_ISSUE_TYPES: &str = "tickets.issueTypes";
    /// `tickets.createFields`
    pub const TICKETS_CREATE_FIELDS: &str = "tickets.createFields";
    /// `tickets.comment`
    pub const TICKETS_COMMENT: &str = "tickets.comment";
    /// `tickets.transition`
    pub const TICKETS_TRANSITION: &str = "tickets.transition";
    /// `tickets.create`
    pub const TICKETS_CREATE: &str = "tickets.create";
    /// `tickets.propose`
    pub const TICKETS_PROPOSE: &str = "tickets.propose";
    /// `tickets.ownProposals`
    pub const TICKETS_OWN_PROPOSALS: &str = "tickets.ownProposals";
    /// `tickets.withdrawProposal`
    pub const TICKETS_WITHDRAW_PROPOSAL: &str = "tickets.withdrawProposal";
    /// `tickets.proposals`
    pub const TICKETS_PROPOSALS: &str = "tickets.proposals";
    /// `tickets.proposalStatus`
    pub const TICKETS_PROPOSAL_STATUS: &str = "tickets.proposalStatus";
    /// `tickets.editProposal`
    pub const TICKETS_EDIT_PROPOSAL: &str = "tickets.editProposal";
    /// `tickets.approveProposal`
    pub const TICKETS_APPROVE_PROPOSAL: &str = "tickets.approveProposal";
    /// `tickets.rejectProposal`
    pub const TICKETS_REJECT_PROPOSAL: &str = "tickets.rejectProposal";
    /// `tickets.resolveProposal`
    pub const TICKETS_RESOLVE_PROPOSAL: &str = "tickets.resolveProposal";
    /// `federation.peerConfig`
    pub const FEDERATION_PEER_CONFIG: &str = "federation.peerConfig";
    /// `federation.addPeer`
    pub const FEDERATION_ADD_PEER: &str = "federation.addPeer";
    /// `federation.removePeer`
    pub const FEDERATION_REMOVE_PEER: &str = "federation.removePeer";
    /// `browser.open`
    pub const BROWSER_OPEN: &str = "browser.open";
    /// `browser.snapshot`
    pub const BROWSER_SNAPSHOT: &str = "browser.snapshot";
    /// `browser.act`
    pub const BROWSER_ACT: &str = "browser.act";
    /// `browser.screenshot`
    pub const BROWSER_SCREENSHOT: &str = "browser.screenshot";
    /// `browser.logs`
    pub const BROWSER_LOGS: &str = "browser.logs";
    /// `browser.evaluate`
    pub const BROWSER_EVALUATE: &str = "browser.evaluate";
    /// `browser.close`
    pub const BROWSER_CLOSE: &str = "browser.close";
    /// `browser.list`
    pub const BROWSER_LIST: &str = "browser.list";
    /// `browser.navigate`
    pub const BROWSER_NAVIGATE: &str = "browser.navigate";
    /// `browser.watch`
    pub const BROWSER_WATCH: &str = "browser.watch";
    /// `browser.unwatch`
    pub const BROWSER_UNWATCH: &str = "browser.unwatch";
    /// `browser.input`
    pub const BROWSER_INPUT: &str = "browser.input";
    /// `browser.pick`
    pub const BROWSER_PICK: &str = "browser.pick";
    /// `browser.decideSite`
    pub const BROWSER_DECIDE_SITE: &str = "browser.decideSite";
    /// `browser.forgetSite`
    pub const BROWSER_FORGET_SITE: &str = "browser.forgetSite";
    /// `browser.end`
    pub const BROWSER_END: &str = "browser.end";
    /// `browser.recordings`
    pub const BROWSER_RECORDINGS: &str = "browser.recordings";
    /// `browser.recording`
    pub const BROWSER_RECORDING: &str = "browser.recording";
    /// `browser.deleteRecordings`
    pub const BROWSER_DELETE_RECORDINGS: &str = "browser.deleteRecordings";
    /// `boards.addImage`
    pub const BOARDS_ADD_IMAGE: &str = "boards.addImage";
    /// `boards.publish`
    pub const BOARDS_PUBLISH: &str = "boards.publish";
    /// `boards.read`
    pub const BOARDS_READ: &str = "boards.read";
    /// `boards.open`
    pub const BOARDS_OPEN: &str = "boards.open";
    /// `boards.design`
    pub const BOARDS_DESIGN: &str = "boards.design";
    /// `memory.note`
    pub const MEMORY_NOTE: &str = "memory.note";
    /// `memory.recall`
    pub const MEMORY_RECALL: &str = "memory.recall";
    /// `memory.forget`
    pub const MEMORY_FORGET: &str = "memory.forget";
    /// `memory.list`
    pub const MEMORY_LIST: &str = "memory.list";
    /// `moves.look`
    pub const MOVES_LOOK: &str = "moves.look";
    /// `moves.brief`
    pub const MOVES_BRIEF: &str = "moves.brief";
    /// `moves.pack`
    pub const MOVES_PACK: &str = "moves.pack";
    /// `moves.read`
    pub const MOVES_READ: &str = "moves.read";
    /// `moves.release`
    pub const MOVES_RELEASE: &str = "moves.release";
    /// `moves.drop`
    pub const MOVES_DROP: &str = "moves.drop";
    /// `moves.folders`
    pub const MOVES_FOLDERS: &str = "moves.folders";
    /// `moves.have`
    pub const MOVES_HAVE: &str = "moves.have";
    /// `moves.receive`
    pub const MOVES_RECEIVE: &str = "moves.receive";
    /// `moves.write`
    pub const MOVES_WRITE: &str = "moves.write";
    /// `moves.unpack`
    pub const MOVES_UNPACK: &str = "moves.unpack";
    /// `moves.start`
    pub const MOVES_START: &str = "moves.start";
    /// `moves.discard`
    pub const MOVES_DISCARD: &str = "moves.discard";
    /// `sessions.moveCheck`
    pub const SESSIONS_MOVE_CHECK: &str = "sessions.moveCheck";
    /// `sessions.move`
    pub const SESSIONS_MOVE: &str = "sessions.move";
    /// `sessions.moves`
    pub const SESSIONS_MOVES: &str = "sessions.moves";
    /// `sessions.moveResume`
    pub const SESSIONS_MOVE_RESUME: &str = "sessions.moveResume";
    /// `sessions.moveCancel`
    pub const SESSIONS_MOVE_CANCEL: &str = "sessions.moveCancel";
}

/// Event topic names. A wildcard topic `a.b.*` becomes `A_B_PREFIX`
/// holding `a.b.`, to build or match a concrete topic.
pub mod events {
    /// `agent.dispatch.failed`
    pub const AGENT_DISPATCH_FAILED: &str = "agent.dispatch.failed";
    /// `agent.dispatch.opened`
    pub const AGENT_DISPATCH_OPENED: &str = "agent.dispatch.opened";
    /// `agent.dispatch.registered`
    pub const AGENT_DISPATCH_REGISTERED: &str = "agent.dispatch.registered";
    /// `agent.dispatch.update`
    pub const AGENT_DISPATCH_UPDATE: &str = "agent.dispatch.update";
    /// `command.focus_agent`
    pub const COMMAND_FOCUS_AGENT: &str = "command.focus_agent";
    /// `command.open_guide`
    pub const COMMAND_OPEN_GUIDE: &str = "command.open_guide";
    /// `command.open_pane`
    pub const COMMAND_OPEN_PANE: &str = "command.open_pane";
    /// `command.open_plugin`
    pub const COMMAND_OPEN_PLUGIN: &str = "command.open_plugin";
    /// `command.open_spawn_dialog`
    pub const COMMAND_OPEN_SPAWN_DIALOG: &str = "command.open_spawn_dialog";
    /// `command.run_action`
    pub const COMMAND_RUN_ACTION: &str = "command.run_action";
    /// `facade.openTerminal`
    pub const FACADE_OPEN_TERMINAL: &str = "facade.openTerminal";
    /// `fs.changed`
    pub const FS_CHANGED: &str = "fs.changed";
    /// `hosts.resources`
    pub const HOSTS_RESOURCES: &str = "hosts.resources";
    /// `hub.peer.connected`
    pub const HUB_PEER_CONNECTED: &str = "hub.peer.connected";
    /// `hub.peer.disconnected`
    pub const HUB_PEER_DISCONNECTED: &str = "hub.peer.disconnected";
    /// `layout.changed`
    pub const LAYOUT_CHANGED: &str = "layout.changed";
    /// `library.changed`
    pub const LIBRARY_CHANGED: &str = "library.changed";
    /// `node.state_changed`
    pub const NODE_STATE_CHANGED: &str = "node.state_changed";
    /// `notifications.posted`
    pub const NOTIFICATIONS_POSTED: &str = "notifications.posted";
    /// `plugin.install.progress`
    pub const PLUGIN_INSTALL_PROGRESS: &str = "plugin.install.progress";
    /// `plugin.loaded`
    pub const PLUGIN_LOADED: &str = "plugin.loaded";
    /// `plugin.log`
    pub const PLUGIN_LOG: &str = "plugin.log";
    /// `plugin.settings.changed`
    pub const PLUGIN_SETTINGS_CHANGED: &str = "plugin.settings.changed";
    /// `plugin.unloaded`
    pub const PLUGIN_UNLOADED: &str = "plugin.unloaded";
    /// `projectGroups.changed`
    pub const PROJECT_GROUPS_CHANGED: &str = "projectGroups.changed";
    /// `projectLinks.changed`
    pub const PROJECT_LINKS_CHANGED: &str = "projectLinks.changed";
    /// `pty.bytes.*`
    pub const PTY_BYTES_PREFIX: &str = "pty.bytes.";
    /// `pty.desync`
    pub const PTY_DESYNC: &str = "pty.desync";
    /// `pty.exit`
    pub const PTY_EXIT: &str = "pty.exit";
    /// `queue.changed`
    pub const QUEUE_CHANGED: &str = "queue.changed";
    /// `jobs.changed`
    pub const JOBS_CHANGED: &str = "jobs.changed";
    /// `sessionArchive.changed`
    pub const SESSION_ARCHIVE_CHANGED: &str = "sessionArchive.changed";
    /// `sessionOpen.changed`
    pub const SESSION_OPEN_CHANGED: &str = "sessionOpen.changed";
    /// `sessionRead.changed`
    pub const SESSION_READ_CHANGED: &str = "sessionRead.changed";
    /// `sessionSeen.changed`
    pub const SESSION_SEEN_CHANGED: &str = "sessionSeen.changed";
    /// `sidebar.changed`
    pub const SIDEBAR_CHANGED: &str = "sidebar.changed";
    /// `sidebar.settingsChanged`
    pub const SIDEBAR_SETTINGS_CHANGED: &str = "sidebar.settingsChanged";
    /// `tickets.proposalsChanged`
    pub const TICKETS_PROPOSALS_CHANGED: &str = "tickets.proposalsChanged";
    /// `config.changed`
    pub const CONFIG_CHANGED: &str = "config.changed";
    /// `lookout.changed`
    pub const LOOKOUT_CHANGED: &str = "lookout.changed";
    /// `sessionTriage.changed`
    pub const SESSION_TRIAGE_CHANGED: &str = "sessionTriage.changed";
    /// `sessions.conversation.*`
    pub const SESSIONS_CONVERSATION_PREFIX: &str = "sessions.conversation.";
    /// `sessions.moves.changed`
    pub const SESSIONS_MOVES_CHANGED: &str = "sessions.moves.changed";
    /// `sessions.snapshot`
    pub const SESSIONS_SNAPSHOT: &str = "sessions.snapshot";
    /// `sessions.statusline`
    pub const SESSIONS_STATUSLINE: &str = "sessions.statusline";
    /// `sidecar.*`
    pub const SIDECAR_PREFIX: &str = "sidecar.";
    /// `workflow.agent.finished`
    pub const WORKFLOW_AGENT_FINISHED: &str = "workflow.agent.finished";
    /// `workflow.completed`
    pub const WORKFLOW_COMPLETED: &str = "workflow.completed";
    /// `workflow.failed`
    pub const WORKFLOW_FAILED: &str = "workflow.failed";
    /// `workflow.started`
    pub const WORKFLOW_STARTED: &str = "workflow.started";
    /// `launch.progress`
    pub const LAUNCH_PROGRESS: &str = "launch.progress";
    /// `browser.changed`
    pub const BROWSER_CHANGED: &str = "browser.changed";
    /// `browser.frame.*`
    pub const BROWSER_FRAME_PREFIX: &str = "browser.frame.";
    /// `browser.recordingsChanged`
    pub const BROWSER_RECORDINGS_CHANGED: &str = "browser.recordingsChanged";
}
