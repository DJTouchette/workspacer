//! Bus method and event-topic names, generated from
//! `services/hub-rs/assets/hub-vocabulary.json`.
//!
//! GENERATED FILE, DO NOT EDIT. Regenerate with
//! `UPDATE_KERNEL_VOCABULARY=1 cargo test --test vocabulary` in `crates/workspacer-kernel`.

/// The `version` of the vocabulary file these consts come from.
pub const VOCABULARY_VERSION: u64 = 1;

/// Every bus method, in vocabulary order.
pub const ALL_METHODS: &[&str] = &[
    methods::AGENTS_CLEAR_GOAL,
    methods::AGENTS_CLOSE,
    methods::AGENTS_DISPATCH_PREPARE,
    methods::AGENTS_DISPATCH_REPLAY,
    methods::AGENTS_FORK,
    methods::AGENTS_LIST,
    methods::AGENTS_NOTIFY_WHEN,
    methods::AGENTS_ORPHANS,
    methods::AGENTS_RENAME,
    methods::AGENTS_REPARENT,
    methods::AGENTS_REPORT_PROGRESS,
    methods::AGENTS_REVIEW,
    methods::AGENTS_SEND_MESSAGE,
    methods::AGENTS_SET_GOAL,
    methods::AGENTS_SPAWN,
    methods::AGENTS_SUMMARIZE_STATUS,
    methods::AGENTS_WINDOWS_SANDBOX_SETUP,
    methods::ANALYTICS_RECENT,
    methods::ANALYTICS_SUMMARY,
    methods::APP_GET_CWD,
    methods::APP_SUPERVISOR_HOME,
    methods::BRAIN_INFO,
    methods::BRIEF_APPEND,
    methods::BRIEF_ARCHIVE,
    methods::BRIEF_CHECK,
    methods::CLAUDE_ANSWER,
    methods::CLAUDE_APPROVE,
    methods::CLAUDE_COMPACT,
    methods::CLAUDE_GATE,
    methods::CLAUDE_HANDOFF_AGENT_BRIEF,
    methods::CLAUDE_HANDOFF_BRIEF,
    methods::CLAUDE_LIST_MODELS,
    methods::CLAUDE_MCP_RECONNECT,
    methods::CLAUDE_PROFILES_ADD,
    methods::CLAUDE_PROFILES_LIST,
    methods::CLAUDE_PROFILES_REMOVE,
    methods::CLAUDE_PROFILES_UPDATE,
    methods::CLAUDE_REVERT,
    methods::CLAUDE_REWIND_FILES,
    methods::CLAUDE_SESSIONS_FOR_DIR,
    methods::CLAUDE_SET_EFFORT,
    methods::CLAUDE_SET_FAST_MODE,
    methods::CLAUDE_SET_MODEL,
    methods::CLAUDE_SET_PERMISSION_MODE,
    methods::CLAUDE_SIGNAL,
    methods::CONFIG_GET,
    methods::CONFIG_GET_PATH,
    methods::CONFIG_RELOAD,
    methods::CONFIG_SAVE,
    methods::DESKTOP_AGENT_RUNTIME_STATUS,
    methods::DESKTOP_AGENT_SUGGEST_TITLE,
    methods::DESKTOP_CLAUDE_PROFILES_ACCOUNTS,
    methods::DESKTOP_CLAUDE_PROFILES_ADD,
    methods::DESKTOP_CLAUDE_PROFILES_ADD_ACCOUNT,
    methods::DESKTOP_CLAUDE_PROFILES_LOGIN_STATUS,
    methods::DESKTOP_CLAUDE_PROFILES_REMOVE,
    methods::DESKTOP_CLAUDE_PROFILES_UPDATE,
    methods::DESKTOP_DIAGNOSE,
    methods::DESKTOP_DISPATCH_HISTORY_READ,
    methods::DESKTOP_DOWNLOAD_PROJECT_ICON,
    methods::DESKTOP_FILE_PICKER_LIST,
    methods::DESKTOP_FLEET_REVIEW_FORGET,
    methods::DESKTOP_FLEET_REVIEW_READ,
    methods::DESKTOP_FLEET_WORKFLOW_REQUEST,
    methods::DESKTOP_HTML_CARD_READ_DIFF,
    methods::DESKTOP_INSTALL_UI_FONT,
    methods::DESKTOP_KEEP_WARM_HEARTBEATS,
    methods::DESKTOP_LOAD_BRIEF_BOARD,
    methods::DESKTOP_MANAGER_REPLACEMENT,
    methods::DESKTOP_MANAGER_REQUEST_PREPARE,
    methods::DESKTOP_MANAGER_REQUEST_SEND,
    methods::DESKTOP_MOVE_BRIEF_CARD,
    methods::DESKTOP_PRICING_GET_RATES,
    methods::DESKTOP_PRICING_SAVE_OVERRIDES,
    methods::DESKTOP_PROVIDER_READINESS,
    methods::DESKTOP_READ_FILE_BYTES,
    methods::DESKTOP_SAVE_CONFIG,
    methods::DESKTOP_SESSION_GRANT_RECONCILE,
    methods::DESKTOP_TASK_INSPECTOR_EDIT,
    methods::DESKTOP_TASK_INSPECTOR_OPEN,
    methods::DESKTOP_TOOLS_STATUS,
    methods::DESKTOP_WORKFLOW_AGENT_CONVERSATION,
    methods::DESKTOP_WORKFLOW_AGENT_TRANSCRIPT,
    methods::DESKTOP_WORKTREE_CREATE,
    methods::DESKTOP_WORKTREE_INFO,
    methods::DESKTOP_WORKTREE_REMOVE,
    methods::FEDERATION_PEERS,
    methods::FEDERATION_PEERS_CONFIG,
    methods::FEDERATION_SAVE_PEERS_CONFIG,
    methods::FILES_RECEIVE_UPLOAD,
    methods::FILES_UPLOAD,
    methods::FLEET_DISPATCH_CAPABILITIES,
    methods::FLEET_DISPATCH_TARGETS,
    methods::FLEET_DISPATCHES,
    methods::FLEET_QUIESCENCE,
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
    methods::GIT_COMMIT_NUMSTAT,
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
    methods::PLUGINS_PREPARE_LAUNCH,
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
    methods::PUSH_UNSUBSCRIBE,
    methods::QUEUE_CANCEL,
    methods::QUEUE_CONFIG,
    methods::QUEUE_LIST,
    methods::QUEUE_SET_CONFIG,
    methods::QUEUE_SUBMIT,
    methods::QUEUE_TARGETS,
    methods::REMOTE_PAIRING_INFO,
    methods::REMOTE_SET_SHARING,
    methods::REMOTE_SHARING_INFO,
    methods::REMOTE_TAILSCALE_INFO,
    methods::REMOTE_TAILSCALE_SERVE,
    methods::REMOTE_TOKEN_GET_OR_CREATE,
    methods::REMOTE_TOKEN_REVOKE,
    methods::REMOTE_TOKENS_LIST,
    methods::REPLAY_CLOSE,
    methods::REPLAY_DIFF,
    methods::REPLAY_OPEN,
    methods::REPLAY_READ,
    methods::REPLAY_SEEK,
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
    methods::SESSION_OPEN_SET,
    methods::SESSION_OPEN_SNOOZE_CLEANUP,
    methods::SESSION_SEEN_GET,
    methods::SESSION_SEEN_MARK,
    methods::SESSIONS_ATTACH_TERMINAL,
    methods::SESSIONS_CONVERSATION,
    methods::SESSIONS_DELETE,
    methods::SESSIONS_DETACH_TERMINAL,
    methods::SESSIONS_KEPT,
    methods::SESSIONS_LIST,
    methods::SESSIONS_LOAD,
    methods::SESSIONS_MCP_STATUS,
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
    methods::SESSIONS_SAVE,
    methods::SESSIONS_SNAPSHOT,
    methods::SESSIONS_SNAPSHOTS,
    methods::SESSIONS_SUBAGENT_CONVERSATION,
    methods::SESSIONS_TASK_OUTPUT,
    methods::SESSIONS_TASK_STOP,
    methods::SESSIONS_TERMINAL_INPUT,
    methods::SESSIONS_TERMINAL_KEEPALIVE,
    methods::SESSIONS_TERMINAL_RESIZE,
    methods::SESSIONS_TRANSCRIPT,
    methods::TERMINALS_CREATE,
    methods::TERMINALS_OPEN,
    methods::TERMINALS_SHELLS,
    methods::UI_ASSET,
    methods::UI_FONTS,
    methods::USAGE_PACING_SCHEDULE,
    methods::USAGE_REPORT,
    methods::USAGE_SET_PACING_SCHEDULE,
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
    /// `agents.clearGoal`
    pub const AGENTS_CLEAR_GOAL: &str = "agents.clearGoal";
    /// `agents.close`
    pub const AGENTS_CLOSE: &str = "agents.close";
    /// `agents.dispatchPrepare`
    pub const AGENTS_DISPATCH_PREPARE: &str = "agents.dispatchPrepare";
    /// `agents.dispatchReplay`
    pub const AGENTS_DISPATCH_REPLAY: &str = "agents.dispatchReplay";
    /// `agents.fork`
    pub const AGENTS_FORK: &str = "agents.fork";
    /// `agents.list`
    pub const AGENTS_LIST: &str = "agents.list";
    /// `agents.notifyWhen`
    pub const AGENTS_NOTIFY_WHEN: &str = "agents.notifyWhen";
    /// `agents.orphans`
    pub const AGENTS_ORPHANS: &str = "agents.orphans";
    /// `agents.rename`
    pub const AGENTS_RENAME: &str = "agents.rename";
    /// `agents.reparent`
    pub const AGENTS_REPARENT: &str = "agents.reparent";
    /// `agents.reportProgress`
    pub const AGENTS_REPORT_PROGRESS: &str = "agents.reportProgress";
    /// `agents.review`
    pub const AGENTS_REVIEW: &str = "agents.review";
    /// `agents.sendMessage`
    pub const AGENTS_SEND_MESSAGE: &str = "agents.sendMessage";
    /// `agents.setGoal`
    pub const AGENTS_SET_GOAL: &str = "agents.setGoal";
    /// `agents.spawn`
    pub const AGENTS_SPAWN: &str = "agents.spawn";
    /// `agents.summarizeStatus`
    pub const AGENTS_SUMMARIZE_STATUS: &str = "agents.summarizeStatus";
    /// `agents.windowsSandboxSetup`
    pub const AGENTS_WINDOWS_SANDBOX_SETUP: &str = "agents.windowsSandboxSetup";
    /// `analytics.recent`
    pub const ANALYTICS_RECENT: &str = "analytics.recent";
    /// `analytics.summary`
    pub const ANALYTICS_SUMMARY: &str = "analytics.summary";
    /// `app.getCwd`
    pub const APP_GET_CWD: &str = "app.getCwd";
    /// `app.supervisorHome`
    pub const APP_SUPERVISOR_HOME: &str = "app.supervisorHome";
    /// `brain.info`
    pub const BRAIN_INFO: &str = "brain.info";
    /// `brief.append`
    pub const BRIEF_APPEND: &str = "brief.append";
    /// `brief.archive`
    pub const BRIEF_ARCHIVE: &str = "brief.archive";
    /// `brief.check`
    pub const BRIEF_CHECK: &str = "brief.check";
    /// `claude.answer`
    pub const CLAUDE_ANSWER: &str = "claude.answer";
    /// `claude.approve`
    pub const CLAUDE_APPROVE: &str = "claude.approve";
    /// `claude.compact`
    pub const CLAUDE_COMPACT: &str = "claude.compact";
    /// `claude.gate`
    pub const CLAUDE_GATE: &str = "claude.gate";
    /// `claude.handoffAgentBrief`
    pub const CLAUDE_HANDOFF_AGENT_BRIEF: &str = "claude.handoffAgentBrief";
    /// `claude.handoffBrief`
    pub const CLAUDE_HANDOFF_BRIEF: &str = "claude.handoffBrief";
    /// `claude.listModels`
    pub const CLAUDE_LIST_MODELS: &str = "claude.listModels";
    /// `claude.mcpReconnect`
    pub const CLAUDE_MCP_RECONNECT: &str = "claude.mcpReconnect";
    /// `claude.profiles.add`
    pub const CLAUDE_PROFILES_ADD: &str = "claude.profiles.add";
    /// `claude.profiles.list`
    pub const CLAUDE_PROFILES_LIST: &str = "claude.profiles.list";
    /// `claude.profiles.remove`
    pub const CLAUDE_PROFILES_REMOVE: &str = "claude.profiles.remove";
    /// `claude.profiles.update`
    pub const CLAUDE_PROFILES_UPDATE: &str = "claude.profiles.update";
    /// `claude.revert`
    pub const CLAUDE_REVERT: &str = "claude.revert";
    /// `claude.rewindFiles`
    pub const CLAUDE_REWIND_FILES: &str = "claude.rewindFiles";
    /// `claude.sessionsForDir`
    pub const CLAUDE_SESSIONS_FOR_DIR: &str = "claude.sessionsForDir";
    /// `claude.setEffort`
    pub const CLAUDE_SET_EFFORT: &str = "claude.setEffort";
    /// `claude.setFastMode`
    pub const CLAUDE_SET_FAST_MODE: &str = "claude.setFastMode";
    /// `claude.setModel`
    pub const CLAUDE_SET_MODEL: &str = "claude.setModel";
    /// `claude.setPermissionMode`
    pub const CLAUDE_SET_PERMISSION_MODE: &str = "claude.setPermissionMode";
    /// `claude.signal`
    pub const CLAUDE_SIGNAL: &str = "claude.signal";
    /// `config.get`
    pub const CONFIG_GET: &str = "config.get";
    /// `config.getPath`
    pub const CONFIG_GET_PATH: &str = "config.getPath";
    /// `config.reload`
    pub const CONFIG_RELOAD: &str = "config.reload";
    /// `config.save`
    pub const CONFIG_SAVE: &str = "config.save";
    /// `desktop.agentRuntimeStatus`
    pub const DESKTOP_AGENT_RUNTIME_STATUS: &str = "desktop.agentRuntimeStatus";
    /// `desktop.agentSuggestTitle`
    pub const DESKTOP_AGENT_SUGGEST_TITLE: &str = "desktop.agentSuggestTitle";
    /// `desktop.claudeProfilesAccounts`
    pub const DESKTOP_CLAUDE_PROFILES_ACCOUNTS: &str = "desktop.claudeProfilesAccounts";
    /// `desktop.claudeProfilesAdd`
    pub const DESKTOP_CLAUDE_PROFILES_ADD: &str = "desktop.claudeProfilesAdd";
    /// `desktop.claudeProfilesAddAccount`
    pub const DESKTOP_CLAUDE_PROFILES_ADD_ACCOUNT: &str = "desktop.claudeProfilesAddAccount";
    /// `desktop.claudeProfilesLoginStatus`
    pub const DESKTOP_CLAUDE_PROFILES_LOGIN_STATUS: &str = "desktop.claudeProfilesLoginStatus";
    /// `desktop.claudeProfilesRemove`
    pub const DESKTOP_CLAUDE_PROFILES_REMOVE: &str = "desktop.claudeProfilesRemove";
    /// `desktop.claudeProfilesUpdate`
    pub const DESKTOP_CLAUDE_PROFILES_UPDATE: &str = "desktop.claudeProfilesUpdate";
    /// `desktop.diagnose`
    pub const DESKTOP_DIAGNOSE: &str = "desktop.diagnose";
    /// `desktop.dispatchHistoryRead`
    pub const DESKTOP_DISPATCH_HISTORY_READ: &str = "desktop.dispatchHistoryRead";
    /// `desktop.downloadProjectIcon`
    pub const DESKTOP_DOWNLOAD_PROJECT_ICON: &str = "desktop.downloadProjectIcon";
    /// `desktop.filePickerList`
    pub const DESKTOP_FILE_PICKER_LIST: &str = "desktop.filePickerList";
    /// `desktop.fleetReviewForget`
    pub const DESKTOP_FLEET_REVIEW_FORGET: &str = "desktop.fleetReviewForget";
    /// `desktop.fleetReviewRead`
    pub const DESKTOP_FLEET_REVIEW_READ: &str = "desktop.fleetReviewRead";
    /// `desktop.fleetWorkflowRequest`
    pub const DESKTOP_FLEET_WORKFLOW_REQUEST: &str = "desktop.fleetWorkflowRequest";
    /// `desktop.htmlCardReadDiff`
    pub const DESKTOP_HTML_CARD_READ_DIFF: &str = "desktop.htmlCardReadDiff";
    /// `desktop.installUiFont`
    pub const DESKTOP_INSTALL_UI_FONT: &str = "desktop.installUiFont";
    /// `desktop.keepWarmHeartbeats`
    pub const DESKTOP_KEEP_WARM_HEARTBEATS: &str = "desktop.keepWarmHeartbeats";
    /// `desktop.loadBriefBoard`
    pub const DESKTOP_LOAD_BRIEF_BOARD: &str = "desktop.loadBriefBoard";
    /// `desktop.managerReplacement`
    pub const DESKTOP_MANAGER_REPLACEMENT: &str = "desktop.managerReplacement";
    /// `desktop.managerRequestPrepare`
    pub const DESKTOP_MANAGER_REQUEST_PREPARE: &str = "desktop.managerRequestPrepare";
    /// `desktop.managerRequestSend`
    pub const DESKTOP_MANAGER_REQUEST_SEND: &str = "desktop.managerRequestSend";
    /// `desktop.moveBriefCard`
    pub const DESKTOP_MOVE_BRIEF_CARD: &str = "desktop.moveBriefCard";
    /// `desktop.pricingGetRates`
    pub const DESKTOP_PRICING_GET_RATES: &str = "desktop.pricingGetRates";
    /// `desktop.pricingSaveOverrides`
    pub const DESKTOP_PRICING_SAVE_OVERRIDES: &str = "desktop.pricingSaveOverrides";
    /// `desktop.providerReadiness`
    pub const DESKTOP_PROVIDER_READINESS: &str = "desktop.providerReadiness";
    /// `desktop.readFileBytes`
    pub const DESKTOP_READ_FILE_BYTES: &str = "desktop.readFileBytes";
    /// `desktop.saveConfig`
    pub const DESKTOP_SAVE_CONFIG: &str = "desktop.saveConfig";
    /// `desktop.sessionGrantReconcile`
    pub const DESKTOP_SESSION_GRANT_RECONCILE: &str = "desktop.sessionGrantReconcile";
    /// `desktop.taskInspectorEdit`
    pub const DESKTOP_TASK_INSPECTOR_EDIT: &str = "desktop.taskInspectorEdit";
    /// `desktop.taskInspectorOpen`
    pub const DESKTOP_TASK_INSPECTOR_OPEN: &str = "desktop.taskInspectorOpen";
    /// `desktop.toolsStatus`
    pub const DESKTOP_TOOLS_STATUS: &str = "desktop.toolsStatus";
    /// `desktop.workflowAgentConversation`
    pub const DESKTOP_WORKFLOW_AGENT_CONVERSATION: &str = "desktop.workflowAgentConversation";
    /// `desktop.workflowAgentTranscript`
    pub const DESKTOP_WORKFLOW_AGENT_TRANSCRIPT: &str = "desktop.workflowAgentTranscript";
    /// `desktop.worktreeCreate`
    pub const DESKTOP_WORKTREE_CREATE: &str = "desktop.worktreeCreate";
    /// `desktop.worktreeInfo`
    pub const DESKTOP_WORKTREE_INFO: &str = "desktop.worktreeInfo";
    /// `desktop.worktreeRemove`
    pub const DESKTOP_WORKTREE_REMOVE: &str = "desktop.worktreeRemove";
    /// `federation.peers`
    pub const FEDERATION_PEERS: &str = "federation.peers";
    /// `federation.peersConfig`
    pub const FEDERATION_PEERS_CONFIG: &str = "federation.peersConfig";
    /// `federation.savePeersConfig`
    pub const FEDERATION_SAVE_PEERS_CONFIG: &str = "federation.savePeersConfig";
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
    /// `fleet.quiescence`
    pub const FLEET_QUIESCENCE: &str = "fleet.quiescence";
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
    /// `git.commitNumstat`
    pub const GIT_COMMIT_NUMSTAT: &str = "git.commitNumstat";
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
    /// `plugins.prepareLaunch`
    pub const PLUGINS_PREPARE_LAUNCH: &str = "plugins.prepareLaunch";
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
    /// `push.unsubscribe`
    pub const PUSH_UNSUBSCRIBE: &str = "push.unsubscribe";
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
    /// `remote.sharingInfo`
    pub const REMOTE_SHARING_INFO: &str = "remote.sharingInfo";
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
    /// `replay.close`
    pub const REPLAY_CLOSE: &str = "replay.close";
    /// `replay.diff`
    pub const REPLAY_DIFF: &str = "replay.diff";
    /// `replay.open`
    pub const REPLAY_OPEN: &str = "replay.open";
    /// `replay.read`
    pub const REPLAY_READ: &str = "replay.read";
    /// `replay.seek`
    pub const REPLAY_SEEK: &str = "replay.seek";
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
    /// `sessionOpen.set`
    pub const SESSION_OPEN_SET: &str = "sessionOpen.set";
    /// `sessionOpen.snoozeCleanup`
    pub const SESSION_OPEN_SNOOZE_CLEANUP: &str = "sessionOpen.snoozeCleanup";
    /// `sessionSeen.get`
    pub const SESSION_SEEN_GET: &str = "sessionSeen.get";
    /// `sessionSeen.mark`
    pub const SESSION_SEEN_MARK: &str = "sessionSeen.mark";
    /// `sessions.attachTerminal`
    pub const SESSIONS_ATTACH_TERMINAL: &str = "sessions.attachTerminal";
    /// `sessions.conversation`
    pub const SESSIONS_CONVERSATION: &str = "sessions.conversation";
    /// `sessions.delete`
    pub const SESSIONS_DELETE: &str = "sessions.delete";
    /// `sessions.detachTerminal`
    pub const SESSIONS_DETACH_TERMINAL: &str = "sessions.detachTerminal";
    /// `sessions.kept`
    pub const SESSIONS_KEPT: &str = "sessions.kept";
    /// `sessions.list`
    pub const SESSIONS_LIST: &str = "sessions.list";
    /// `sessions.load`
    pub const SESSIONS_LOAD: &str = "sessions.load";
    /// `sessions.mcpStatus`
    pub const SESSIONS_MCP_STATUS: &str = "sessions.mcpStatus";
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
    /// `sessions.save`
    pub const SESSIONS_SAVE: &str = "sessions.save";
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
    /// `terminals.create`
    pub const TERMINALS_CREATE: &str = "terminals.create";
    /// `terminals.open`
    pub const TERMINALS_OPEN: &str = "terminals.open";
    /// `terminals.shells`
    pub const TERMINALS_SHELLS: &str = "terminals.shells";
    /// `ui.asset`
    pub const UI_ASSET: &str = "ui.asset";
    /// `ui.fonts`
    pub const UI_FONTS: &str = "ui.fonts";
    /// `usage.pacingSchedule`
    pub const USAGE_PACING_SCHEDULE: &str = "usage.pacingSchedule";
    /// `usage.report`
    pub const USAGE_REPORT: &str = "usage.report";
    /// `usage.setPacingSchedule`
    pub const USAGE_SET_PACING_SCHEDULE: &str = "usage.setPacingSchedule";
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
