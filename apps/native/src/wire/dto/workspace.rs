//! Workspace payloads: the project registry snapshot, parsed into
//! [`crate::workspace::projects::Registry`].
use serde_json::Value;

use crate::features::Reply;
use crate::workspace::project_groups::{self, Groups};
use crate::workspace::project_links;
use crate::workspace::projects::{
    GitSettings, IDENTITY_ONLY, Registry, RegistryEntry, parse_color,
};
use crate::workspace::pull_requests::Threads;

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

/// A registry snapshot (`Request::Projects` and the project writes answer
/// one; see [`crate::workspace::projects::registry`]): `{revision, projects:
/// {key: entry}, favourites, recent, configured, worktreeRoot}`. Anything
/// missing reads as empty.
pub fn registry(snapshot: &Value) -> Registry {
    let text = |entry: &Value, field: &str| {
        entry[field]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    Registry {
        revision: snapshot["revision"].as_u64().unwrap_or(0),
        projects: snapshot["projects"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, entry)| {
                (
                    key.clone(),
                    RegistryEntry {
                        label: text(entry, "label"),
                        color: parse_color(&entry["color"]),
                        icon: entry["icon"].as_str().map(Into::into),
                        favicon: text(entry, "favicon"),
                        icon_file: text(entry, "iconFile"),
                        favourite: entry["favourite"].as_bool(),
                        last_opened: entry["lastOpened"].as_f64().map(|ms| ms as i64),
                        git: GitSettings::parse(&entry["git"]),
                        configured: entry
                            .as_object()
                            .is_none_or(|m| m.keys().any(|k| !IDENTITY_ONLY.contains(&k.as_str()))),
                    },
                )
            })
            .collect(),
        favourites: strings(&snapshot["favourites"]),
        recent: strings(&snapshot["recent"]),
        configured: strings(&snapshot["configured"]),
        worktree_root: snapshot["worktreeRoot"].as_str().unwrap_or("").to_owned(),
    }
}

/// `projectGroups.list` (or a save/remove's refreshed list); no answer
/// without a `groups` array.
impl Reply for Groups {
    fn parse(reply: &Value) -> Option<Self> {
        project_groups::parse(reply)
    }
}

/// Project links and their matrix; no answer unless an object.
impl Reply for project_links::Snapshot {
    fn parse(reply: &Value) -> Option<Self> {
        reply
            .is_object()
            .then(|| project_links::Snapshot::parse(reply))
    }
}

/// `pr.threads` (or an action's refreshed threads); no answer for `null`.
impl Reply for Threads {
    fn parse(reply: &Value) -> Option<Self> {
        (!reply.is_null()).then(|| Threads::parse(reply))
    }
}
