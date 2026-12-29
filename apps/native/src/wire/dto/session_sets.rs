//! The hub's shared session sets (`sessionArchive.*`, `sessionOpen.*`,
//! `sessionSeen.*`, `sessionTriage.*`), parsed into [`crate::sessions::sets`].
use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::Value;

use crate::kernel::SessionId;
use crate::sessions::sets::{ArchiveSet, Later, OpenSet, Pin, SidebarSet, TriageSet, UnseenSet};
use crate::sessions::state::{HiddenSessions, Tidied, Uploaded};

/// `{id: ms}` as a map. A value that is not an integer still lists the id
/// (membership is what the sets mean) and reads as 0.
fn stamps(value: &Value) -> BTreeMap<SessionId, i64> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(id, at)| (SessionId::from(id.as_str()), at.as_i64().unwrap_or(0)))
        .collect()
}

/// A `sessionArchive` document: `{version, archived: {sessionId: archivedAtMs}}`.
pub fn archive_set(value: &Value) -> Result<ArchiveSet> {
    ensure!(
        value["version"].as_i64().is_some() && value["archived"].is_object(),
        "The hub returned no session archive."
    );
    Ok(ArchiveSet {
        version: value["version"].as_i64().unwrap_or(0),
        archived: stamps(&value["archived"]),
    })
}

/// A `sessionOpen` document: `{version, open: {sessionId: sinceMs},
/// ended: {sessionId: endedAtMs}, cleanup: {suggested, ended}}`; `ended` and
/// `cleanup` may be absent. Any other shape (an older hub's `{ok:false}`
/// answer) is refused, so it never reads as an empty open set that would
/// un-pause every session.
pub fn open_set(value: &Value) -> Result<OpenSet> {
    ensure!(
        value["version"].as_i64().is_some()
            && value["open"].is_object()
            && (value["ended"].is_null() || value["ended"].is_object()),
        "The hub returned no open-session set."
    );
    let cleanup = &value["cleanup"];
    Ok(OpenSet {
        version: value["version"].as_i64().unwrap_or(0),
        open: stamps(&value["open"]),
        ended: stamps(&value["ended"]),
        cleanup_suggested: (cleanup["suggested"] == true)
            .then(|| cleanup["ended"].as_u64())
            .flatten()
            .filter(|n| *n > 0),
    })
}

/// A `sessionSeen` document: `{version, unseen: {sessionId: finishedAtMs}}`.
/// Only integer stamps count as unseen.
pub fn unseen_set(value: &Value) -> Result<UnseenSet> {
    ensure!(
        value["version"].as_i64().is_some() && value["unseen"].is_object(),
        "The hub returned no finished-turn marks."
    );
    Ok(UnseenSet {
        version: value["version"].as_i64().unwrap_or(0),
        unseen: value["unseen"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(id, at)| Some((SessionId::from(id.as_str()), at.as_i64()?)))
            .collect(),
    })
}

/// A `sidebar.settings` document: `{version, view, firstTidyDecided,
/// cleared: {key: mark}}`. A malformed mark is skipped.
pub fn sidebar_set(value: &Value) -> Result<SidebarSet> {
    use crate::shell::navigation::SidebarView;
    ensure!(
        value["version"].as_i64().is_some() && value["cleared"].is_object(),
        "The hub returned no sidebar settings."
    );
    Ok(SidebarSet {
        version: value["version"].as_i64().unwrap_or(0),
        view: match value["view"].as_str() {
            Some("status") => Some(SidebarView::Status),
            Some("triage") => Some(SidebarView::Triage),
            _ => None,
        },
        first_tidy_decided: value["firstTidyDecided"] == true,
        cleared: value["cleared"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(key, mark)| {
                Some((key.clone(), serde_json::from_value(mark.clone()).ok()?))
            })
            .collect(),
    })
}

/// A `sessionTriage` document: `{version, pinned: {root: {order, at}},
/// later: {root: {until, at}}, done: {root: {at}}, resurfaced: {root: ms}}`.
/// Only `version` is required; a missing or malformed map reads as empty and
/// a malformed entry is skipped, so a newer hub's additions never blank the
/// view. `later.until` may be null (until brought back by hand).
pub fn triage_set(value: &Value) -> Result<TriageSet> {
    ensure!(
        value["version"].as_i64().is_some() && value.is_object(),
        "The hub returned no triage document."
    );
    let entries = |key: &str| {
        value[key]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(id, entry)| (SessionId::from(id.as_str()), entry))
    };
    let at = |entry: &Value| entry["at"].as_i64().unwrap_or(0);
    // The Lookout's own entries: `by: "lookout"`, with a string reason of
    // at most 200 characters (a longer one is cut; any other type is none).
    let by_lookout = |key: &str| {
        entries(key)
            .filter(|(_, entry)| entry["by"].as_str() == Some("lookout"))
            .map(|(id, entry)| {
                let reason = entry["reason"]
                    .as_str()
                    .map(str::trim)
                    .filter(|reason| !reason.is_empty())
                    .map(|reason| reason.chars().take(200).collect::<String>());
                (id, reason)
            })
            .collect()
    };
    Ok(TriageSet {
        version: value["version"].as_i64().unwrap_or(0),
        pinned: entries("pinned")
            .filter(|(_, entry)| entry.is_object())
            .map(|(id, entry)| {
                let pin = Pin {
                    order: entry["order"].as_i64(),
                    at: at(entry),
                };
                (id, pin)
            })
            .collect(),
        later: entries("later")
            .filter(|(_, entry)| {
                entry.is_object() && (entry["until"].is_null() || entry["until"].is_i64())
            })
            .map(|(id, entry)| {
                let later = Later {
                    until: entry["until"].as_i64(),
                    at: at(entry),
                };
                (id, later)
            })
            .collect(),
        done: entries("done")
            .filter(|(_, entry)| entry.is_object())
            .map(|(id, entry)| (id, at(entry)))
            .collect(),
        resurfaced: entries("resurfaced")
            .filter_map(|(id, at)| Some((id, at.as_i64()?)))
            .collect(),
        by_lookout: crate::sessions::sets::LookoutMarks {
            pinned: by_lookout("pinned"),
            later: by_lookout("later"),
            done: by_lookout("done"),
        },
        by_merge: entries("done")
            .filter(|(_, entry)| entry["by"].as_str() == Some("merge"))
            .map(|(id, _)| id)
            .collect(),
    })
}

/// `sessionOpen.cleanup`'s `hidden`, only when it is a list of ids (the
/// receipt an undo restores from); anything else is no answer.
pub fn cleanup_hidden(reply: &Value) -> Option<Vec<SessionId>> {
    #[derive(serde::Deserialize)]
    struct Cleaned {
        hidden: Vec<SessionId>,
    }
    Cleaned::deserialize(reply)
        .ok()
        .map(|cleaned| cleaned.hidden)
}

/// `sessionOpen.cleanup`: the ids it hid.
impl crate::requests::Reply for HiddenSessions {
    fn parse(reply: &Value) -> Option<Self> {
        Some(HiddenSessions(
            reply["hidden"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect(),
        ))
    }
}

/// `sessionTriage.doneMany`: the roots it moved and how many it skipped.
impl crate::requests::Reply for Tidied {
    fn parse(reply: &Value) -> Option<Self> {
        Some(Tidied {
            applied: reply["applied"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect(),
            skipped: reply["skipped"].as_array().map_or(0, Vec::len),
        })
    }
}

/// `files.upload`; no answer without the stored path.
impl crate::requests::Reply for Uploaded {
    fn parse(reply: &Value) -> Option<Self> {
        Some(Uploaded {
            name: reply["name"].as_str().map(str::to_owned),
            path: reply["path"].as_str()?.to_owned(),
            size: reply["size"].as_u64(),
        })
    }
}
