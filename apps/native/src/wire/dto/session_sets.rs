//! The hub's shared session sets (`sessionArchive.*`, `sessionOpen.*`,
//! `sessionSeen.*`), parsed into [`crate::sessions::sets`].
use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::Value;

use crate::kernel::SessionId;
use crate::sessions::sets::{ArchiveSet, OpenSet, UnseenSet};
use crate::sessions::state::{HiddenSessions, Uploaded};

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
