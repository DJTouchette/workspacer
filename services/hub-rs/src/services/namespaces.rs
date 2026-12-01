//! Which context owns which bus namespace.
//!
//! A method's namespace is the text before its first `.` (`sessions` in
//! `sessions.list`). [`OWNERS`] gives each namespace its one owning context
//! (domain model, section 3). The runtime records which context's `install`
//! registered each handler (`Registrar::enter`), and
//! [`registration_violations`] holds every registration to this table.
//!
//! Today's method names do not all follow their context: Claude profiles
//! answer as `claude.profiles.*`, layout presets as `sessions.*`, project
//! links as `projects.*` inside the work queue, and the hub-to-hub dispatch
//! methods keep `agents.*` (domain model, section 5). [`EXCEPTIONS`] lists
//! each such method by name, with the context that registers it. The
//! bus-rename steps (domain model, section 5a) move those methods into their
//! owner's namespace; the list must only shrink.
use std::collections::BTreeMap;

/// A hub context whose `install` registers bus handlers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Context {
    Sessions,
    Launch,
    Fleet,
    Scheduling,
    Usage,
    Accounts,
    Workspace,
    Topology,
    /// The app shell (generic, not a domain).
    Shell,
    /// The hub runtime itself: the plugin host.
    Runtime,
}

impl Context {
    pub fn name(self) -> &'static str {
        match self {
            Context::Sessions => "sessions",
            Context::Launch => "launch",
            Context::Fleet => "fleet",
            Context::Scheduling => "scheduling",
            Context::Usage => "usage",
            Context::Accounts => "accounts",
            Context::Workspace => "workspace",
            Context::Topology => "topology",
            Context::Shell => "shell",
            Context::Runtime => "runtime",
        }
    }
}

impl std::fmt::Display for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

use Context::*;

/// Each namespace's owning context: today's names first, then the target
/// names of section 3 that no method uses yet (`launch`, `workQueue`,
/// `layoutPresets`, ...), so a renamed method lands in an owned namespace.
/// `desktop` has no owner on purpose: every `desktop.*` method is an
/// exception until it is renamed or deleted.
pub const OWNERS: &[(&str, Context)] = &[
    // Sessions absorbed the agent controls and provider-agnostic `claude.*`;
    // what is left of `agents` and `claude` is listed in the exceptions.
    ("sessions", Sessions),
    ("sessionArchive", Sessions),
    ("sessionOpen", Sessions),
    ("sessionSeen", Sessions),
    ("terminals", Sessions),
    ("files", Sessions),
    ("agents", Sessions),
    ("claude", Sessions),
    ("launch", Launch),
    ("fleet", Fleet),
    ("fleetWorkflows", Fleet),
    ("workflows", Fleet),
    ("brief", Fleet),
    ("briefs", Fleet),
    ("jobs", Scheduling),
    ("queue", Scheduling),
    ("workQueue", Scheduling),
    ("usage", Usage),
    ("routing", Usage),
    ("pricing", Usage),
    ("analytics", Usage),
    ("profiles", Accounts),
    ("projects", Workspace),
    ("projectGroups", Workspace),
    ("projectLinks", Workspace),
    ("fs", Workspace),
    ("git", Workspace),
    ("worktrees", Workspace),
    ("pr", Workspace),
    ("library", Workspace),
    ("search", Workspace),
    ("hosts", Topology),
    ("host", Topology),
    ("nodes", Topology),
    ("federation", Topology),
    ("remote", Topology),
    ("push", Topology),
    ("machine", Topology),
    ("brain", Topology),
    ("providerRelay", Topology),
    ("config", Shell),
    ("layout", Shell),
    ("layouts", Shell),
    ("layoutPresets", Shell),
    ("ui", Shell),
    ("app", Shell),
    ("notifications", Shell),
    ("plugins", Runtime),
];

/// Methods registered today by a context that does not own their namespace,
/// as (method, registering context). Only shrinks; see the module doc.
///
/// Only the standalone composition is checked: `fleet.selectDispatchModel`,
/// which Topology registers with a workers-only pairing, is not listed.
pub const EXCEPTIONS: &[(&str, Context)] = &[
    // Handoff briefs are Launch, but the session live controls compose
    // them from the live session (target: move the composition into Launch).
    ("launch.handoffAgentBrief", Sessions),
    ("launch.handoffBrief", Sessions),
    ("launch.handoffSummaryBrief", Sessions),
    // Remote dispatch to paired workers is Topology.
    ("agents.dispatchPrepare", Topology),
    ("agents.dispatchReplay", Topology),
    // Dispatch targets and quiescence are answered by Topology's remote
    // dispatch and machine power.
    ("fleet.dispatchCapabilities", Topology),
    ("fleet.dispatchTargets", Topology),
    ("fleet.quiescence", Topology),
    // Profiles are Accounts (target `profiles.*`).
    ("claude.profiles.add", Accounts),
    ("claude.profiles.list", Accounts),
    ("claude.profiles.remove", Accounts),
    ("claude.profiles.update", Accounts),
    // Saved layout presets are Shell (target `layoutPresets.*`).
    ("sessions.delete", Shell),
    ("sessions.list", Shell),
    ("sessions.load", Shell),
    ("sessions.save", Shell),
    // A session's pull request link is held by the session service.
    ("pr.link", Sessions),
    ("pr.session", Sessions),
    ("pr.unlink", Sessions),
    // Project links live in the work queue (target `projectLinks.*`).
    ("projects.linkMatrix", Scheduling),
    ("projects.links", Scheduling),
    ("projects.removeLink", Scheduling),
    ("projects.setLink", Scheduling),
    // The work queue's admission gate reads host resources.
    ("host.resources", Scheduling),
    // The hub's working directory is answered by the files service.
    ("app.getCwd", Workspace),
    // `desktop.*` (no owner; section 8: no `desktop.*` namespace).
    ("desktop.claudeProfilesAdd", Accounts),
    ("desktop.claudeProfilesUpdate", Accounts),
    ("desktop.diagnose", Shell),
    ("desktop.downloadProjectIcon", Shell),
    ("desktop.htmlCardReadDiff", Shell),
    ("desktop.providerReadiness", Shell),
    ("desktop.saveConfig", Shell),
    ("desktop.fleetWorkflowRequest", Fleet),
];

/// The namespace of `method`: the text before its first `.`.
pub fn namespace(method: &str) -> &str {
    method
        .split_once('.')
        .map_or(method, |(namespace, _)| namespace)
}

/// The context that owns `method`'s namespace, if the table names one.
pub fn owner(method: &str) -> Option<Context> {
    let namespace = namespace(method);
    OWNERS
        .iter()
        .find(|(owned, _)| *owned == namespace)
        .map(|(_, context)| *context)
}

/// Every registration that breaks the table: a method registered outside
/// any context, in a namespace no context owns, or by a context other than
/// its namespace's owner without an [`EXCEPTIONS`] entry; and every exception
/// that no longer matches a registration (so the list only shrinks).
pub fn registration_violations(registered: &BTreeMap<String, Option<Context>>) -> Vec<String> {
    let mut problems = Vec::new();
    for (method, context) in registered {
        let Some(context) = context else {
            problems.push(format!(
                "{method} is registered outside any context install"
            ));
            continue;
        };
        let excepted = EXCEPTIONS.contains(&(method.as_str(), *context));
        match owner(method) {
            None if !excepted => problems.push(format!(
                "{method} (registered by {context}): no context owns namespace `{}`",
                namespace(method)
            )),
            Some(owner) if owner != *context && !excepted => problems.push(format!(
                "{method} is registered by {context}, but `{}` belongs to {owner}",
                namespace(method)
            )),
            Some(owner) if owner == *context && excepted => problems.push(format!(
                "{method}: stale exception, {context} owns `{}`",
                namespace(method)
            )),
            _ => {}
        }
    }
    for (method, context) in EXCEPTIONS {
        if registered.get(*method) != Some(&Some(*context)) {
            problems.push(format!(
                "stale exception: {method} is not registered by {context}"
            ));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_namespace_has_one_owner_and_each_exception_one_entry() {
        let mut seen = std::collections::BTreeSet::new();
        for (namespace, _) in OWNERS {
            assert!(seen.insert(*namespace), "{namespace} owned twice");
        }
        let mut seen = std::collections::BTreeSet::new();
        for (method, _) in EXCEPTIONS {
            assert!(seen.insert(*method), "{method} excepted twice");
        }
    }
}
