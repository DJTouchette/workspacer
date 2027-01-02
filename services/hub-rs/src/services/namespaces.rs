//! Which context owns which bus namespace.
//!
//! A method's namespace is the text before its first `.` (`sessions` in
//! `sessions.snapshots`). [`OWNERS`] gives each namespace its one owning context
//! (domain model, section 3). The runtime records which context's `install`
//! registered each handler (`Registrar::enter`), and
//! [`registration_violations`] holds every registration to this table.
//!
//! Every method is named in its owner's namespace (domain model, section
//! 5a), except the few kept on purpose: the hub-to-hub dispatch methods,
//! which an older peer still calls or answers by their old names, and
//! `fleet.quiescence`, which jobs and the CLI address by name.
//! [`EXCEPTIONS`] lists each by name, with the context that registers it;
//! the list must only shrink.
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
    /// The built-in browser agents test in and the user watches.
    Browser,
    /// The pages agents make for the user.
    Boards,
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
            Context::Browser => "browser",
            Context::Boards => "boards",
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
/// names of section 3 that no method uses yet (`workQueue`, `worktrees`,
/// `pricing`), so a renamed method lands in an owned namespace. `agents`
/// and `desktop` have no owner on purpose: no context names a method
/// `agents.*` (only the hub-to-hub exceptions keep it) and no `desktop.*`
/// method remains.
pub const OWNERS: &[(&str, Context)] = &[
    ("sessions", Sessions),
    ("sessionArchive", Sessions),
    ("sessionOpen", Sessions),
    ("sessionRead", Sessions),
    ("sessionSeen", Sessions),
    ("sessionTriage", Sessions),
    ("sidebar", Sessions),
    ("terminals", Sessions),
    ("files", Sessions),
    ("launch", Launch),
    ("fleet", Fleet),
    ("workflows", Fleet),
    ("briefs", Fleet),
    ("lookout", Fleet),
    ("jobs", Scheduling),
    ("queue", Scheduling),
    ("workQueue", Scheduling),
    ("usage", Usage),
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
    ("tickets", Workspace),
    ("library", Workspace),
    ("memory", Workspace),
    ("search", Workspace),
    ("hosts", Topology),
    ("nodes", Topology),
    ("federation", Topology),
    ("remote", Topology),
    ("push", Topology),
    ("moves", Topology),
    ("machine", Topology),
    ("brain", Topology),
    ("providerRelay", Topology),
    ("browser", Browser),
    ("boards", Boards),
    ("chats", Sessions),
    ("config", Shell),
    ("layout", Shell),
    ("layoutPresets", Shell),
    ("ui", Shell),
    ("app", Shell),
    ("notifications", Shell),
    ("plugins", Runtime),
];

/// Methods registered by a context that does not own their namespace, as
/// (method, registering context). Only shrinks; see the module doc.
pub const EXCEPTIONS: &[(&str, Context)] = &[
    // Hub-to-hub remote dispatch (domain model, section 5: an older peer
    // calls or answers these names; renaming them needs a hub protocol
    // version that both sides speak). Topology's remote dispatch answers
    // them.
    ("agents.dispatchPrepare", Topology),
    ("agents.dispatchReplay", Topology),
    ("fleet.dispatchCapabilities", Topology),
    ("fleet.dispatchTargets", Topology),
    // Whether this machine may sleep: Topology's machine power answers it.
    // Kept because user-authored jobs and `workspacer fleet quiescence`
    // address it by name.
    ("fleet.quiescence", Topology),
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
