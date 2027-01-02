//! Compatibility registration sets from Go brain/handlers.go. New local
//! handlers do not become remotely callable just because they were installed.
use super::Scope;
use std::collections::{BTreeMap, BTreeSet};
const CATALOG: &[&str] = &[
    "config.get",
    "config.reload",
    "config.getPath",
    "config.save",
    "launch.models",
    "profiles.list",
    "profiles.add",
    "profiles.update",
    "profiles.remove",
    "library.list",
    "library.save",
    "library.remove",
    "layoutPresets.list",
    "layoutPresets.load",
    "layoutPresets.save",
    "layoutPresets.delete",
    "sessions.forDirectory",
    "fs.listDir",
    "fs.read",
    "fs.write",
    "fs.compareWrite",
    "fs.listEntries",
];
const FULL: &[&str] = &[
    "files.receiveUpload",
    "workflows.request",
    "launch.spawn",
    "launch.fork",
    "launch.continueOutside",
    "launch.prewarm",
    "sessions.sendMessage",
    "sessions.review",
    "sessions.setGoal",
    "sessions.clearGoal",
    "sessions.windowsSandboxSetup",
    "sessions.rename",
    "terminals.create",
    "terminals.run",
    "sessions.servers",
    "sessions.approve",
    "sessions.answer",
    "sessions.signal",
    "sessions.gate",
    "sessions.react",
    "sessions.compact",
    "sessions.rewindFiles",
    "sessions.revert",
    "sessions.checkpoints",
    "sessions.turnDiff",
    "sessions.restoreCheckpoint",
    "sessions.setPermissionMode",
    "sessions.setEffort",
    "sessions.setModel",
    "launch.handoffBrief",
    "launch.handoffAgentBrief",
    "launch.handoffSummaryBrief",
    "sessions.transcript",
    "sessions.conversation",
    "sessions.subagentConversation",
    "sessions.taskOutput",
    "sessions.taskStop",
    "sessions.mcpStatus",
    "sessions.mcpReconnect",
    "sessions.setFastMode",
    "sessions.queueAdd",
    "sessions.queueUpdate",
    "sessions.queueRemove",
    "sessions.queueMove",
    "sessions.queueSendNow",
    "sessions.queueClear",
    "sessions.queueResume",
    "sessions.continueAtReset",
    "sessions.approveSame",
    "sessions.endAndResume",
    "sessions.snapshots",
    "sessions.snapshot",
    "sessions.terminalInput",
    "sessions.terminalResize",
    "sessions.attachTerminal",
    "sessions.terminalKeepalive",
    "sessions.detachTerminal",
    "sessions.recent",
    "sessions.history",
    "sessions.outside",
    "sessions.chatImport",
    "sessions.importChats",
    "sessions.search",
    "sessions.find",
    "sessions.changedFiles",
    "sessions.forget",
    "fleet.reportProgress",
    "fleet.notifyWhen",
    "sessions.close",
    "sessions.orphans",
    "sessions.reparent",
    "agents.dispatchReplay",
    "agents.dispatchPrepare",
    "fleet.dispatchCapabilities",
    "fleet.dispatchTargets",
    "briefs.append",
    "briefs.check",
    "briefs.archive",
    "terminals.open",
    "launch.providers",
    "fs.cwd",
    "fs.readImage",
    "fs.watch",
    "fs.unwatch",
    "search.files",
    "search.project",
    "git.status",
    "git.log",
    "git.diff",
    "git.numstat",
    "git.commitDiff",
    "git.branchChanges",
    "git.branchDiff",
    "git.stage",
    "git.unstage",
    "git.commit",
    "git.push",
    "git.pull",
    "git.fetch",
    "git.updateDefault",
    "worktrees.bases",
    "worktrees.list",
    "worktrees.check",
    "worktrees.restore",
    "git.discard",
    "git.applyLines",
    "git.undoDiscard",
    "git.init",
    "pr.providers",
    "pr.detect",
    "pr.forBranch",
    "pr.get",
    "pr.threads",
    "pr.diff",
    "pr.checkLog",
    "pr.search",
    "pr.inbox",
    "tickets.providers",
    "tickets.mine",
    "tickets.search",
    "tickets.get",
    "tickets.attachment",
    "tickets.transitions",
    "tickets.projects",
    "tickets.issueTypes",
    "tickets.createFields",
    "tickets.propose",
    "tickets.ownProposals",
    "tickets.proposalStatus",
    "tickets.withdrawProposal",
    "memory.note",
    "memory.recall",
    "memory.forget",
    "memory.list",
    "pr.reply",
    "pr.comment",
    "pr.rerunCheck",
    "pr.resolve",
    "pr.draft",
    "pr.create",
    "sessions.linkPullRequest",
    "sessions.references",
    "sessions.attachReference",
    "sessions.detachReference",
    "sessions.unlinkPullRequest",
    "sessions.pullRequest",
    "usage.refresh",
    "notifications.post",
    "analytics.summary",
    "analytics.recent",
    "ui.asset",
];
pub(super) const TOPICS: &[&str] = &[
    "sessions.snapshot",
    "sessions.statusline",
    "pty.bytes.*",
    "fs.changed",
    "library.changed",
    "facade.openTerminal",
    "workflow.started",
    "workflow.completed",
    "workflow.failed",
    "workflow.agent.finished",
    "agent.dispatch.update",
    "tickets.proposalsChanged",
];
pub(super) fn offered(scope: Scope, available: &BTreeSet<String>) -> BTreeMap<String, String> {
    let mut allowed: BTreeSet<String> = CATALOG.iter().map(|method| (*method).into()).collect();
    if scope == Scope::Full {
        allowed.extend(FULL.iter().map(|method| (*method).into()));
        // The owner-only methods (once `desktop.*`): the full relay offers
        // them, and the central hub still answers them only to its owner.
        // `remote.*` is about the central hub's own paired devices, which it
        // answers itself.
        allowed.extend(
            crate::auth::owner_methods()
                // Its frames do not cross the relay, so neither does the
                // built-in browser, nor the boards it opens on loopback.
                // How long chats are kept is each machine's own.
                .filter(|method| {
                    !["remote.", "browser.", "boards.", "chats."]
                        .iter()
                        .any(|own| method.starts_with(own))
                })
                .map(str::to_string),
        );
    }
    let mut methods = allowed
        .into_iter()
        .filter_map(|method| {
            let local = if method == "files.receiveUpload"
                && !available.contains(&method)
                && available.contains("files.upload")
            {
                "files.upload".into()
            } else {
                method.clone()
            };
            available.contains(&local).then_some((method, local))
        })
        .collect::<BTreeMap<_, _>>();
    methods.insert("brain.info".into(), "brain.info".into());
    methods
}
pub(super) fn event_allowed(
    topic: &str,
    accepted: &BTreeSet<String>,
    demand: &BTreeSet<String>,
) -> bool {
    if topic.starts_with("sessions.conversation.") {
        return demand.contains(topic) && accepted.contains("sessions.conversation");
    }
    if !TOPICS
        .iter()
        .any(|pattern| crate::protocol::matches(pattern, topic))
    {
        return false;
    }
    static SPEC: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    let spec = SPEC.get_or_init(|| {
        serde_json::from_str(include_str!("../../assets/hub-vocabulary.json")).unwrap()
    });
    let publisher = spec["topics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|spec| {
            spec["Pattern"]
                .as_str()
                .is_some_and(|pattern| crate::protocol::matches(pattern, topic))
        })
        .max_by_key(|spec| spec["Pattern"].as_str().unwrap().len())
        .and_then(|spec| spec["Publisher"].as_str())
        .unwrap_or("");
    if !publisher.is_empty() {
        accepted.contains(publisher)
    } else {
        accepted.contains("workflows.request")
    }
}
