//! Bus names an earlier release used and this one does not: methods it
//! answered and event topics it published.
//!
//! The tables are `renamedMethods`, `droppedMethods`, `renamedEvents` and
//! `droppedEvents` of `contracts/backend-capabilities.json`, compiled in.
//!
//! - Stored data that names a method (a job's `call` action or context step)
//!   outlives a rename, so it is read through [`current`] instead of being
//!   invoked as written.
//! - A plugin manifest may not claim a namespace one of these names used
//!   ([`namespaces`]).
//! - Nobody but a trusted connection may publish a retired topic
//!   ([`is_retired_topic`]): unregistered topics are open to plugins, and a
//!   consumer written against an older release would act on a forged one.
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

/// What became of a method name this hub no longer answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Retired {
    /// Renamed, or merged into another method: call that one instead.
    Replaced(&'static str),
    /// Removed with no replacement, for this reason.
    Dropped(&'static str),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Contract {
    renamed_methods: BTreeMap<String, String>,
    dropped_methods: BTreeMap<String, Dropped>,
    renamed_events: BTreeMap<String, String>,
    dropped_events: BTreeMap<String, Dropped>,
}
fn contract() -> &'static Contract {
    static CONTRACT: OnceLock<Contract> = OnceLock::new();
    CONTRACT.get_or_init(|| {
        serde_json::from_str(include_str!("../../../contracts/backend-capabilities.json"))
            .expect("backend capability contract")
    })
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Dropped {
    reason: String,
    #[serde(default)]
    merged_into: Option<String>,
}

fn table() -> &'static BTreeMap<&'static str, Retired> {
    static TABLE: OnceLock<BTreeMap<&'static str, Retired>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let contract = contract();
        let mut table = BTreeMap::new();
        for (old, new) in &contract.renamed_methods {
            table.insert(old.as_str(), Retired::Replaced(new.as_str()));
        }
        for (old, dropped) in &contract.dropped_methods {
            let retired = match dropped.merged_into.as_deref() {
                Some(new) if !new.is_empty() => Retired::Replaced(new),
                _ => Retired::Dropped(dropped.reason.as_str()),
            };
            table.insert(old.as_str(), retired);
        }
        table
    })
}

/// What became of `method`, when this hub no longer answers it. A name the
/// current vocabulary has is never retired, even if an older one shared it.
pub fn lookup(method: &str) -> Option<Retired> {
    if is_current(method) {
        return None;
    }
    let mut retired = table().get(method)?.clone();
    // Follow a replacement that was itself renamed later.
    for _ in 0..8 {
        match retired {
            Retired::Replaced(next) if !is_current(next) => match table().get(next) {
                Some(further) => retired = further.clone(),
                None => break,
            },
            _ => break,
        }
    }
    Some(retired)
}

/// The name to call for `method` today: itself unless it was renamed or
/// merged. `None` when it was dropped with no replacement.
pub fn current(method: &str) -> Option<&str> {
    match lookup(method) {
        None => Some(method),
        Some(Retired::Replaced(new)) => Some(new),
        Some(Retired::Dropped(_)) => None,
    }
}

/// A method the current bus vocabulary names.
pub fn is_current(method: &str) -> bool {
    workspacer_kernel::vocabulary::ALL_METHODS.contains(&method)
}

/// Every topic pattern an earlier release published and this one does not
/// (`agent.snapshot`, `agent.conversation.*`, `sessions.stateChanged`, ...).
fn retired_topics() -> impl Iterator<Item = &'static str> {
    let contract = contract();
    contract
        .renamed_events
        .keys()
        .chain(contract.dropped_events.keys())
        .map(String::as_str)
}

/// A topic an earlier release published and this one retired. A live topic
/// is never retired, even where an old pattern would cover it.
pub fn is_retired_topic(topic: &str) -> bool {
    !workspacer_kernel::vocabulary::ALL_TOPICS.contains(&topic)
        && retired_topics().any(|pattern| crate::protocol::matches(pattern, topic))
}

/// Every namespace a retired method or event used.
pub fn namespaces() -> &'static BTreeSet<&'static str> {
    static NAMESPACES: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    NAMESPACES.get_or_init(|| {
        table()
            .keys()
            .copied()
            .chain(retired_topics())
            .filter_map(|name| name.split('.').next())
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn renamed_and_merged_names_lead_to_a_current_method() {
        assert_eq!(current("agents.spawn"), Some("launch.spawn"));
        assert_eq!(current("claude.listModels"), Some("launch.models"));
        assert_eq!(current("agents.list"), Some("sessions.snapshots"));
        assert_eq!(current("layouts.save"), Some("layoutPresets.save"));
        assert_eq!(current("sessions.list"), Some("layoutPresets.list"));
        assert_eq!(current("launch.spawn"), Some("launch.spawn"));
        assert_eq!(current("myplugin.do"), Some("myplugin.do"));
        assert!(matches!(
            lookup("usage.pacingSchedule"),
            Some(Retired::Dropped(reason)) if !reason.is_empty()
        ));
        assert_eq!(current("replay.open"), None);
        for (old, retired) in table() {
            if let Some(Retired::Replaced(new)) = lookup(old) {
                assert!(
                    is_current(new),
                    "{old} leads to {new}, which no hub answers"
                );
            }
            assert!(
                !is_current(old) || lookup(old).is_none(),
                "{old}: {retired:?}"
            );
        }
    }
    #[test]
    fn retired_namespaces_cover_the_old_families() {
        for namespace in [
            "claude",
            "desktop",
            "providers",
            "layouts",
            "host",
            "brief",
            "replay",
            "projects",
            "agents",
            "agent",
            "fleetWorkflows",
            "pr",
            "notify",
        ] {
            assert!(namespaces().contains(namespace), "{namespace}");
        }
    }
    #[test]
    fn retired_topics_are_the_renamed_and_dropped_events_and_never_a_live_one() {
        for topic in [
            "sessions.stateChanged",
            "agent.state_changed",
            "agent.snapshot",
            "agent.statusline",
            "agent.conversation.s1",
            "host.resources",
            "notify.post",
            "projects.linksChanged",
        ] {
            assert!(is_retired_topic(topic), "{topic}");
        }
        for topic in [
            "sessions.snapshot",
            "sessions.conversation.s1",
            "agent.dispatch.update",
            "notifications.posted",
            "myplugin.changed",
        ] {
            assert!(!is_retired_topic(topic), "{topic}");
        }
    }
}
