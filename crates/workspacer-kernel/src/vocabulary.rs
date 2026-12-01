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
    methods::AGENTS_FORK,
    methods::AGENTS_SPAWN,
    methods::AGENTS_SUMMARIZE_STATUS,
    methods::ANALYTICS_RECENT,
    methods::ANALYTICS_SUMMARY,
    methods::APP_GET_CWD,
    methods::BRAIN_INFO,
    methods::BRIEF_APPEND,
    methods::BRIEF_ARCHIVE,
    methods::BRIEF_CHECK,
    methods::CLAUDE_HANDOFF_AGENT_BRIEF,
    methods::CLAUDE_HANDOFF_BRIEF,
    methods::CLAUDE_LIST_MODELS,
    methods::CLAUDE_PROFILES_ADD,
    methods::CLAUDE_PROFILES_LIST,
    methods::CLAUDE_PROFILES_REMOVE,
    methods::CLAUDE_PROFILES_UPDATE,
    methods::CONFIG_GET,
    methods::CONFIG_GET_PATH,
    methods::CONFIG_RELOAD,
    methods::CONFIG_SAVE,
    methods::DESKTOP_CLAUDE_PROFILES_ADD,
    methods::DESKTOP_CLAUDE_PROFILES_UPDATE,
    methods::DESKTOP_DIAGNOSE,
    methods::DESKTOP_DOWNLOAD_PROJECT_ICON,
    methods::DESKTOP_FLEET_WORKFLOW_REQUEST,
    methods::DESKTOP_HTML_CARD_READ_DIFF,
    methods::DESKTOP_PROVIDER_READINESS,
    methods::DESKTOP_SAVE_CONFIG,
    methods::FEDERATION_PEERS,
    methods::FILES_RECEIVE_UPLOAD,
    methods::FILES_UPLOAD,
    methods::FLEET_DISPATCH_CAPABILITIES,
    methods::FLEET_DISPATCH_TARGETS,
    methods::FLEET_DISPATCHES,
    methods::FLEET_NOTIFY_WHEN,
    methods::FLEET_QUIESCENCE,
    methods::FLEET_REPORT_PROGRESS,
    methods::FLEET_SELECT_DISPATCH_MODEL,
    methods::FLEET_WORKFLOWS_REQUEST,
    methods::FS_LIST_DIR,
    methods::FS_LIST_ENTRIES,
    methods::FS_READ,
    methods::FS_READ_IMAGE,
    methods::FS_UNWATCH,
    methods::FS_WATCH,
    methods::FS_WRITE,
    methods::GIT_COMMIT,
    methods::GIT_COMMIT_DIFF,
    methods::GIT_DIFF,
    methods::GIT_DISCARD,
    methods::GIT_LOG,
    methods::GIT_NUMSTAT,
    methods::GIT_PUSH,
    methods::GIT_PULL,
    methods::GIT_STAGE,
    methods::GIT_STATUS,
    methods::GIT_UNSTAGE,
    methods::HOST_RESOURCES,
    methods::JOBS_HISTORY,
    methods::JOBS_LIST,
    methods::JOBS_PROPOSE,
    methods::JOBS_REMOVE,
    methods::JOBS_RUN,
    methods::JOBS_UPSERT,
    methods::LAYOUT_GET,
    methods::LAYOUT_SET,
    methods::LAYOUTS_DELETE,
    methods::LAYOUTS_LIST,
    methods::LAYOUTS_SAVE,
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
    methods::PROJECTS_LINK_MATRIX,
    methods::PROJECTS_LINKS,
    methods::PROJECTS_REMOVE_LINK,
    methods::PROJECTS_SET_LINK,
    methods::PROVIDERS_CHECK_ALL,
    methods::PROVIDERS_LIST_MODELS,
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
    methods::REMOTE_SET_SHARING,
    methods::REMOTE_TAILSCALE_INFO,
    methods::REMOTE_TAILSCALE_SERVE,
    methods::REMOTE_TOKEN_GET_OR_CREATE,
    methods::REMOTE_TOKEN_REVOKE,
    methods::REMOTE_TOKENS_LIST,
    methods::ROUTING_PREFERENCES_GET,
    methods::ROUTING_PREFERENCES_RESET,
    methods::ROUTING_PREFERENCES_SAVE,
    methods::ROUTING_PREFERENCES_VALIDATE,
    methods::ROUTING_PREVIEW,
    methods::ROUTING_SELECT,
    methods::SEARCH_PROJECT,
    methods::SESSION_ARCHIVE_GET,
    methods::SESSION_ARCHIVE_SET,
    methods::SESSION_ARCHIVE_SET_MANY,
    methods::SESSION_OPEN_CLEANUP,
    methods::SESSION_OPEN_GET,
    methods::SESSION_OPEN_SNOOZE_CLEANUP,
    methods::SESSION_SEEN_GET,
    methods::SESSION_SEEN_MARK,
    methods::SESSIONS_ANSWER,
    methods::SESSIONS_APPROVE,
    methods::SESSIONS_ATTACH_TERMINAL,
    methods::SESSIONS_CLEAR_GOAL,
    methods::SESSIONS_CLOSE,
    methods::SESSIONS_COMPACT,
    methods::SESSIONS_CONVERSATION,
    methods::SESSIONS_DELETE,
    methods::SESSIONS_DETACH_TERMINAL,
    methods::SESSIONS_GATE,
    methods::SESSIONS_KEPT,
    methods::SESSIONS_LIST,
    methods::SESSIONS_LOAD,
    methods::SESSIONS_MCP_RECONNECT,
    methods::SESSIONS_MCP_STATUS,
    methods::SESSIONS_ORPHANS,
    methods::SESSIONS_QUEUE_ADD,
    methods::SESSIONS_QUEUE_CLEAR,
    methods::SESSIONS_QUEUE_MOVE,
    methods::SESSIONS_QUEUE_REMOVE,
    methods::SESSIONS_QUEUE_RESUME,
    methods::SESSIONS_QUEUE_SEND_NOW,
    methods::SESSIONS_QUEUE_UPDATE,
    methods::SESSIONS_FORGET,
    methods::SESSIONS_HISTORY,
    methods::SESSIONS_RECENT,
    methods::SESSIONS_RENAME,
    methods::SESSIONS_REPARENT,
    methods::SESSIONS_REVERT,
    methods::SESSIONS_REVIEW,
    methods::SESSIONS_REWIND_FILES,
    methods::SESSIONS_SAVE,
    methods::SESSIONS_SEND_MESSAGE,
    methods::SESSIONS_SESSIONS_FOR_DIR,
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
    methods::TERMINALS_CREATE,
    methods::TERMINALS_OPEN,
    methods::TERMINALS_SHELLS,
    methods::UI_ASSET,
    methods::USAGE_REPORT,
    methods::CLAUDE_HANDOFF_SUMMARY_BRIEF,
    methods::FEDERATION_RESUME_PEER,
    methods::FS_COMPARE_WRITE,
    methods::PR_COMMENT,
    methods::PR_LINK,
    methods::PR_REPLY,
    methods::PR_RESOLVE,
    methods::PR_UNLINK,
    methods::USAGE_REFRESH,
    methods::PR_DETECT,
    methods::PR_FOR_BRANCH,
    methods::PR_GET,
    methods::PR_PROVIDERS,
    methods::PR_SESSION,
    methods::PR_THREADS,
];

/// Every event topic pattern, verbatim and in vocabulary order. A
/// trailing `*` matches any suffix.
pub const ALL_TOPICS: &[&str] = &[
    "agent.conversation.*",
    "agent.dispatch.failed",
    "agent.dispatch.opened",
    "agent.dispatch.registered",
    "agent.dispatch.update",
    "agent.snapshot",
    "agent.state_changed",
    "agent.statusline",
    "command.focus_agent",
    "command.open_guide",
    "command.open_pane",
    "command.open_plugin",
    "command.open_spawn_dialog",
    "command.run_action",
    "facade.openTerminal",
    "fs.changed",
    "host.resources",
    "hub.peer.connected",
    "hub.peer.disconnected",
    "layout.changed",
    "library.changed",
    "node.state_changed",
    "notify.post",
    "plugin.install.progress",
    "plugin.loaded",
    "plugin.log",
    "plugin.settings.changed",
    "plugin.unloaded",
    "projectGroups.changed",
    "projects.linksChanged",
    "pty.bytes.*",
    "pty.desync",
    "pty.exit",
    "queue.changed",
    "routing.decision",
    "sessionArchive.changed",
    "sessionOpen.changed",
    "sessionSeen.changed",
    "sidecar.*",
    "workflow.agent.finished",
    "workflow.completed",
    "workflow.failed",
    "workflow.started",
];

/// Bus method names (`namespace.verb`).
pub mod methods {
    /// `agents.dispatchPrepare`
    pub const AGENTS_DISPATCH_PREPARE: &str = "agents.dispatchPrepare";
    /// `agents.dispatchReplay`
    pub const AGENTS_DISPATCH_REPLAY: &str = "agents.dispatchReplay";
    /// `agents.fork`
    pub const AGENTS_FORK: &str = "agents.fork";
    /// `agents.spawn`
    pub const AGENTS_SPAWN: &str = "agents.spawn";
    /// `agents.summarizeStatus`
    pub const AGENTS_SUMMARIZE_STATUS: &str = "agents.summarizeStatus";
    /// `analytics.recent`
    pub const ANALYTICS_RECENT: &str = "analytics.recent";
    /// `analytics.summary`
    pub const ANALYTICS_SUMMARY: &str = "analytics.summary";
    /// `app.getCwd`
    pub const APP_GET_CWD: &str = "app.getCwd";
    /// `brain.info`
    pub const BRAIN_INFO: &str = "brain.info";
    /// `brief.append`
    pub const BRIEF_APPEND: &str = "brief.append";
    /// `brief.archive`
    pub const BRIEF_ARCHIVE: &str = "brief.archive";
    /// `brief.check`
    pub const BRIEF_CHECK: &str = "brief.check";
    /// `claude.handoffAgentBrief`
    pub const CLAUDE_HANDOFF_AGENT_BRIEF: &str = "claude.handoffAgentBrief";
    /// `claude.handoffBrief`
    pub const CLAUDE_HANDOFF_BRIEF: &str = "claude.handoffBrief";
    /// `claude.listModels`
    pub const CLAUDE_LIST_MODELS: &str = "claude.listModels";
    /// `claude.profiles.add`
    pub const CLAUDE_PROFILES_ADD: &str = "claude.profiles.add";
    /// `claude.profiles.list`
    pub const CLAUDE_PROFILES_LIST: &str = "claude.profiles.list";
    /// `claude.profiles.remove`
    pub const CLAUDE_PROFILES_REMOVE: &str = "claude.profiles.remove";
    /// `claude.profiles.update`
    pub const CLAUDE_PROFILES_UPDATE: &str = "claude.profiles.update";
    /// `config.get`
    pub const CONFIG_GET: &str = "config.get";
    /// `config.getPath`
    pub const CONFIG_GET_PATH: &str = "config.getPath";
    /// `config.reload`
    pub const CONFIG_RELOAD: &str = "config.reload";
    /// `config.save`
    pub const CONFIG_SAVE: &str = "config.save";
    /// `desktop.claudeProfilesAdd`
    pub const DESKTOP_CLAUDE_PROFILES_ADD: &str = "desktop.claudeProfilesAdd";
    /// `desktop.claudeProfilesUpdate`
    pub const DESKTOP_CLAUDE_PROFILES_UPDATE: &str = "desktop.claudeProfilesUpdate";
    /// `desktop.diagnose`
    pub const DESKTOP_DIAGNOSE: &str = "desktop.diagnose";
    /// `desktop.downloadProjectIcon`
    pub const DESKTOP_DOWNLOAD_PROJECT_ICON: &str = "desktop.downloadProjectIcon";
    /// `desktop.fleetWorkflowRequest`
    pub const DESKTOP_FLEET_WORKFLOW_REQUEST: &str = "desktop.fleetWorkflowRequest";
    /// `desktop.htmlCardReadDiff`
    pub const DESKTOP_HTML_CARD_READ_DIFF: &str = "desktop.htmlCardReadDiff";
    /// `desktop.providerReadiness`
    pub const DESKTOP_PROVIDER_READINESS: &str = "desktop.providerReadiness";
    /// `desktop.saveConfig`
    pub const DESKTOP_SAVE_CONFIG: &str = "desktop.saveConfig";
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
    /// `fleet.dispatches`
    pub const FLEET_DISPATCHES: &str = "fleet.dispatches";
    /// `fleet.notifyWhen`
    pub const FLEET_NOTIFY_WHEN: &str = "fleet.notifyWhen";
    /// `fleet.quiescence`
    pub const FLEET_QUIESCENCE: &str = "fleet.quiescence";
    /// `fleet.reportProgress`
    pub const FLEET_REPORT_PROGRESS: &str = "fleet.reportProgress";
    /// `fleet.selectDispatchModel`
    pub const FLEET_SELECT_DISPATCH_MODEL: &str = "fleet.selectDispatchModel";
    /// `fleetWorkflows.request`
    pub const FLEET_WORKFLOWS_REQUEST: &str = "fleetWorkflows.request";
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
    /// `git.commit`
    pub const GIT_COMMIT: &str = "git.commit";
    /// `git.commitDiff`
    pub const GIT_COMMIT_DIFF: &str = "git.commitDiff";
    /// `git.diff`
    pub const GIT_DIFF: &str = "git.diff";
    /// `git.discard`
    pub const GIT_DISCARD: &str = "git.discard";
    /// `git.log`
    pub const GIT_LOG: &str = "git.log";
    /// `git.numstat`
    pub const GIT_NUMSTAT: &str = "git.numstat";
    /// `git.push`
    pub const GIT_PUSH: &str = "git.push";
    /// `git.pull`
    pub const GIT_PULL: &str = "git.pull";
    /// `git.stage`
    pub const GIT_STAGE: &str = "git.stage";
    /// `git.status`
    pub const GIT_STATUS: &str = "git.status";
    /// `git.unstage`
    pub const GIT_UNSTAGE: &str = "git.unstage";
    /// `host.resources`
    pub const HOST_RESOURCES: &str = "host.resources";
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
    /// `layout.get`
    pub const LAYOUT_GET: &str = "layout.get";
    /// `layout.set`
    pub const LAYOUT_SET: &str = "layout.set";
    /// `layouts.delete`
    pub const LAYOUTS_DELETE: &str = "layouts.delete";
    /// `layouts.list`
    pub const LAYOUTS_LIST: &str = "layouts.list";
    /// `layouts.save`
    pub const LAYOUTS_SAVE: &str = "layouts.save";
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
    /// `projects.linkMatrix`
    pub const PROJECTS_LINK_MATRIX: &str = "projects.linkMatrix";
    /// `projects.links`
    pub const PROJECTS_LINKS: &str = "projects.links";
    /// `projects.removeLink`
    pub const PROJECTS_REMOVE_LINK: &str = "projects.removeLink";
    /// `projects.setLink`
    pub const PROJECTS_SET_LINK: &str = "projects.setLink";
    /// `providers.checkAll`
    pub const PROVIDERS_CHECK_ALL: &str = "providers.checkAll";
    /// `providers.listModels`
    pub const PROVIDERS_LIST_MODELS: &str = "providers.listModels";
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
    /// `routing.preferences.get`
    pub const ROUTING_PREFERENCES_GET: &str = "routing.preferences.get";
    /// `routing.preferences.reset`
    pub const ROUTING_PREFERENCES_RESET: &str = "routing.preferences.reset";
    /// `routing.preferences.save`
    pub const ROUTING_PREFERENCES_SAVE: &str = "routing.preferences.save";
    /// `routing.preferences.validate`
    pub const ROUTING_PREFERENCES_VALIDATE: &str = "routing.preferences.validate";
    /// `routing.preview`
    pub const ROUTING_PREVIEW: &str = "routing.preview";
    /// `routing.select`
    pub const ROUTING_SELECT: &str = "routing.select";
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
    /// `sessionSeen.get`
    pub const SESSION_SEEN_GET: &str = "sessionSeen.get";
    /// `sessionSeen.mark`
    pub const SESSION_SEEN_MARK: &str = "sessionSeen.mark";
    /// `sessions.answer`
    pub const SESSIONS_ANSWER: &str = "sessions.answer";
    /// `sessions.approve`
    pub const SESSIONS_APPROVE: &str = "sessions.approve";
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
    /// `sessions.delete`
    pub const SESSIONS_DELETE: &str = "sessions.delete";
    /// `sessions.detachTerminal`
    pub const SESSIONS_DETACH_TERMINAL: &str = "sessions.detachTerminal";
    /// `sessions.gate`
    pub const SESSIONS_GATE: &str = "sessions.gate";
    /// `sessions.kept`
    pub const SESSIONS_KEPT: &str = "sessions.kept";
    /// `sessions.list`
    pub const SESSIONS_LIST: &str = "sessions.list";
    /// `sessions.load`
    pub const SESSIONS_LOAD: &str = "sessions.load";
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
    /// `sessions.queueSendNow`
    pub const SESSIONS_QUEUE_SEND_NOW: &str = "sessions.queueSendNow";
    /// `sessions.queueUpdate`
    pub const SESSIONS_QUEUE_UPDATE: &str = "sessions.queueUpdate";
    /// `sessions.forget`
    pub const SESSIONS_FORGET: &str = "sessions.forget";
    /// `sessions.history`
    pub const SESSIONS_HISTORY: &str = "sessions.history";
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
    /// `sessions.save`
    pub const SESSIONS_SAVE: &str = "sessions.save";
    /// `sessions.sendMessage`
    pub const SESSIONS_SEND_MESSAGE: &str = "sessions.sendMessage";
    /// `sessions.sessionsForDir`
    pub const SESSIONS_SESSIONS_FOR_DIR: &str = "sessions.sessionsForDir";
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
    /// `terminals.create`
    pub const TERMINALS_CREATE: &str = "terminals.create";
    /// `terminals.open`
    pub const TERMINALS_OPEN: &str = "terminals.open";
    /// `terminals.shells`
    pub const TERMINALS_SHELLS: &str = "terminals.shells";
    /// `ui.asset`
    pub const UI_ASSET: &str = "ui.asset";
    /// `usage.report`
    pub const USAGE_REPORT: &str = "usage.report";
    /// `claude.handoffSummaryBrief`
    pub const CLAUDE_HANDOFF_SUMMARY_BRIEF: &str = "claude.handoffSummaryBrief";
    /// `federation.resumePeer`
    pub const FEDERATION_RESUME_PEER: &str = "federation.resumePeer";
    /// `fs.compareWrite`
    pub const FS_COMPARE_WRITE: &str = "fs.compareWrite";
    /// `pr.comment`
    pub const PR_COMMENT: &str = "pr.comment";
    /// `pr.link`
    pub const PR_LINK: &str = "pr.link";
    /// `pr.reply`
    pub const PR_REPLY: &str = "pr.reply";
    /// `pr.resolve`
    pub const PR_RESOLVE: &str = "pr.resolve";
    /// `pr.unlink`
    pub const PR_UNLINK: &str = "pr.unlink";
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
    /// `pr.session`
    pub const PR_SESSION: &str = "pr.session";
    /// `pr.threads`
    pub const PR_THREADS: &str = "pr.threads";
}

/// Event topic names. A wildcard topic `a.b.*` becomes `A_B_PREFIX`
/// holding `a.b.`, to build or match a concrete topic.
pub mod events {
    /// `agent.conversation.*`
    pub const AGENT_CONVERSATION_PREFIX: &str = "agent.conversation.";
    /// `agent.dispatch.failed`
    pub const AGENT_DISPATCH_FAILED: &str = "agent.dispatch.failed";
    /// `agent.dispatch.opened`
    pub const AGENT_DISPATCH_OPENED: &str = "agent.dispatch.opened";
    /// `agent.dispatch.registered`
    pub const AGENT_DISPATCH_REGISTERED: &str = "agent.dispatch.registered";
    /// `agent.dispatch.update`
    pub const AGENT_DISPATCH_UPDATE: &str = "agent.dispatch.update";
    /// `agent.snapshot`
    pub const AGENT_SNAPSHOT: &str = "agent.snapshot";
    /// `agent.state_changed`
    pub const AGENT_STATE_CHANGED: &str = "agent.state_changed";
    /// `agent.statusline`
    pub const AGENT_STATUSLINE: &str = "agent.statusline";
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
    /// `host.resources`
    pub const HOST_RESOURCES: &str = "host.resources";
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
    /// `notify.post`
    pub const NOTIFY_POST: &str = "notify.post";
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
    /// `projects.linksChanged`
    pub const PROJECTS_LINKS_CHANGED: &str = "projects.linksChanged";
    /// `pty.bytes.*`
    pub const PTY_BYTES_PREFIX: &str = "pty.bytes.";
    /// `pty.desync`
    pub const PTY_DESYNC: &str = "pty.desync";
    /// `pty.exit`
    pub const PTY_EXIT: &str = "pty.exit";
    /// `queue.changed`
    pub const QUEUE_CHANGED: &str = "queue.changed";
    /// `routing.decision`
    pub const ROUTING_DECISION: &str = "routing.decision";
    /// `sessionArchive.changed`
    pub const SESSION_ARCHIVE_CHANGED: &str = "sessionArchive.changed";
    /// `sessionOpen.changed`
    pub const SESSION_OPEN_CHANGED: &str = "sessionOpen.changed";
    /// `sessionSeen.changed`
    pub const SESSION_SEEN_CHANGED: &str = "sessionSeen.changed";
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
}
