//! Bus method names an earlier release answered and this one does not.
//!
//! The table is `renamedMethods` and `droppedMethods` of
//! `contracts/backend-capabilities.json`, compiled in. Stored data that names a
//! method (a job's `call` action or context step) outlives a rename, so it is
//! read through [`current`] instead of being invoked as written.
use serde::Deserialize;
use std::{collections::BTreeMap, sync::OnceLock};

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
        let contract: Contract =
            serde_json::from_str(include_str!("../../../contracts/backend-capabilities.json"))
                .expect("backend capability contract");
        let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
        let mut table = BTreeMap::new();
        for (old, new) in contract.renamed_methods {
            table.insert(leak(old), Retired::Replaced(leak(new)));
        }
        for (old, dropped) in contract.dropped_methods {
            let retired = match dropped.merged_into {
                Some(new) if !new.is_empty() => Retired::Replaced(leak(new)),
                _ => Retired::Dropped(leak(dropped.reason)),
            };
            table.insert(leak(old), retired);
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
}
