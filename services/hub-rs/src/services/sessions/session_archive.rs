//! Hub-owned session archive: which sessions the user tucked away.
//!
//! Archiving is a VIEW decision, shared by every client of this hub (native,
//! web, desktop) so archiving in one hides the session in all of them. It is
//! deliberately not a lifecycle operation: nothing here stops, signals or
//! forgets a session, and a running archived session keeps running. The
//! conversation, transcript and daemon row are untouched; restoring is
//! removing the id again.
//!
//! This is not claudemon's `archived` row field. That one is derived (stopped
//! and idle past seven days) and liveness checks read it as "not live"; this
//! set is explicit user intent and can hold a live session.
//!
//! The document is `{version, archived: {sessionId: archivedAtMs}}`. Every
//! accepted change bumps `version` and publishes the whole document as
//! `sessionArchive.changed`, so a client converges from either the event or a
//! `sessionArchive.get` after a reconnect.
use crate::{Handle, protocol::Event, runtime::params::lenient};
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, path::PathBuf, sync::Mutex};
use workspacer_kernel::SessionId;

/// `sessionArchive.set` parameters.
#[derive(Deserialize, Default, Clone)]
#[serde(default, rename_all = "camelCase")]
pub struct Set {
    #[serde(deserialize_with = "lenient")]
    pub session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    pub archived: Option<bool>,
}

impl Set {
    /// Archive (`true`) or restore (`false`) `session`.
    pub fn new(session: impl Into<SessionId>, archived: bool) -> Self {
        Self {
            session_id: Some(session.into()),
            archived: Some(archived),
        }
    }
}

/// Upper bound on archived ids, so a looping caller cannot grow the file
/// without limit. Far above the daemon's retained history.
pub const MAX_ARCHIVED: usize = 10_000;
const MAX_ID_BYTES: usize = 256;
/// `sessionArchive.setMany` accepts at most this many ids per call.
pub const MAX_BULK: usize = 1_000;

pub struct SessionArchive {
    document: Mutex<Value>,
    path: Option<PathBuf>,
    hub: Option<Handle>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_BYTES && !id.chars().any(char::is_control)
}

/// Keep only well-formed `id → timestamp` entries from a persisted document.
fn sanitize(archived: &Value) -> Map<String, Value> {
    archived
        .as_object()
        .map(|entries| {
            entries
                .iter()
                .filter(|(id, at)| valid_id(id) && at.as_i64().is_some())
                .take(MAX_ARCHIVED)
                .map(|(id, at)| (id.clone(), at.clone()))
                .collect()
        })
        .unwrap_or_default()
}

impl SessionArchive {
    pub fn open(path: Option<PathBuf>, hub: Option<Handle>) -> Self {
        let mut document = json!({"version":0,"archived":{}});
        if let Some(path) = &path {
            match std::fs::read(path) {
                Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                    Ok(value) if value.is_object() => {
                        document = json!({
                            "version": value["version"].as_i64().unwrap_or(0).max(0),
                            "archived": sanitize(&value["archived"]),
                        });
                    }
                    _ => {
                        eprintln!("session archive: persisted document is invalid; starting empty")
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => eprintln!("session archive: could not read persisted document: {e}"),
            }
        }
        Self {
            document: Mutex::new(document),
            path,
            hub,
        }
    }

    pub fn get(&self) -> Value {
        self.document.lock().unwrap().clone()
    }

    /// Which of `ids` are archived. Asked on every session update, so it reads
    /// the document in place: it may list thousands.
    pub fn archived<'a>(&self, ids: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
        let document = self.document.lock().unwrap();
        let archived = &document["archived"];
        ids.into_iter()
            .filter(|id| archived.get(*id).is_some())
            .collect()
    }

    /// `{sessionIds: [..], archived}`: archive or restore many sessions as ONE
    /// change (one version bump, one `sessionArchive.changed`), e.g. a sidebar
    /// cleanup or its Undo. Every id is validated before anything changes; ids
    /// already in the requested state are skipped. Returns the document and the
    /// ids that actually changed.
    pub fn set_many(&self, params: Value) -> Result<(Value, Vec<String>)> {
        let Some(ids) = params["sessionIds"].as_array() else {
            bail!("sessionArchive.setMany requires {{ sessionIds, archived }}");
        };
        let Some(archived) = params["archived"].as_bool() else {
            bail!("sessionArchive.setMany requires a boolean archived");
        };
        if ids.len() > MAX_BULK {
            bail!("sessionArchive.setMany: at most {MAX_BULK} sessions per call");
        }
        let mut wanted = Vec::with_capacity(ids.len());
        for id in ids {
            match id.as_str() {
                Some(id) if valid_id(id) => wanted.push(id.to_owned()),
                _ => bail!("sessionArchive.setMany: invalid sessionId"),
            }
        }
        self.set_ids(&wanted, archived)
    }

    /// The bulk change behind `setMany` and the sidebar cleanup, without the
    /// per-call cap (the cleanup may hide more than one call's worth, still as
    /// one change). Invalid ids are refused before anything changes.
    pub fn set_ids(&self, ids: &[String], archived: bool) -> Result<(Value, Vec<String>)> {
        let mut wanted: Vec<String> = Vec::with_capacity(ids.len());
        for id in ids {
            if !valid_id(id) {
                bail!("sessionArchive: invalid sessionId");
            }
            if !wanted.contains(id) {
                wanted.push(id.clone());
            }
        }
        let mut document = self.document.lock().unwrap();
        let changed: Vec<String> = wanted
            .into_iter()
            .filter(|id| document["archived"].get(id).is_some() != archived)
            .collect();
        if changed.is_empty() {
            return Ok((document.clone(), changed));
        }
        let mut next = document.clone();
        let entries = next["archived"].as_object_mut().expect("archive map");
        if archived {
            if entries.len() + changed.len() > MAX_ARCHIVED {
                bail!("sessionArchive.setMany: archive is full ({MAX_ARCHIVED} sessions)");
            }
            let at = json!(chrono::Utc::now().timestamp_millis());
            for id in &changed {
                entries.insert(id.clone(), at.clone());
            }
        } else {
            for id in &changed {
                entries.remove(id);
            }
        }
        next["version"] = json!(document["version"].as_i64().unwrap_or(0) + 1);
        if let Some(path) = &self.path {
            crate::services::platform::atomic_json(path, &next, false)?;
        }
        *document = next;
        if let Some(hub) = &self.hub
            && let Err(error) = hub.publish(Event::new(
                "sessionArchive.changed",
                "hub",
                document.clone(),
            ))
        {
            eprintln!(
                "session archive: version {} is committed but its change event could not be queued: {error}",
                document["version"]
            );
        }
        Ok((document.clone(), changed))
    }

    /// `{sessionId, archived}`: archive (true) or restore (false) one session.
    /// Idempotent — a no-op change keeps the version and publishes nothing.
    /// The session was deleted for good. Whether it was archived.
    pub fn forget(&self, id: &str) -> Result<bool> {
        let archived = self.document.lock().unwrap()["archived"].get(id).is_some();
        if archived {
            self.set(Set::new(id, false))?;
        }
        Ok(archived)
    }

    pub fn set(&self, params: Set) -> Result<Value> {
        let Some(id) = params.session_id.as_ref().map(SessionId::as_str) else {
            bail!("sessionArchive.set requires {{ sessionId, archived }}");
        };
        let Some(archived) = params.archived else {
            bail!("sessionArchive.set requires a boolean archived");
        };
        if !valid_id(id) {
            bail!("sessionArchive.set: invalid sessionId");
        }
        let mut document = self.document.lock().unwrap();
        let present = document["archived"].get(id).is_some();
        if present == archived {
            return Ok(document.clone());
        }
        let mut next = document.clone();
        let entries = next["archived"].as_object_mut().expect("archive map");
        if archived {
            if entries.len() >= MAX_ARCHIVED {
                bail!("sessionArchive.set: archive is full ({MAX_ARCHIVED} sessions)");
            }
            entries.insert(id.into(), json!(chrono::Utc::now().timestamp_millis()));
        } else {
            entries.remove(id);
        }
        next["version"] = json!(document["version"].as_i64().unwrap_or(0) + 1);
        // Persist before acknowledging: an archive that would silently come
        // back after a restart is worse than a refused click.
        if let Some(path) = &self.path {
            crate::services::platform::atomic_json(path, &next, false)?;
        }
        *document = next;
        if let Some(hub) = &self.hub
            && let Err(error) = hub.publish(Event::new(
                "sessionArchive.changed",
                "hub",
                document.clone(),
            ))
        {
            eprintln!(
                "session archive: version {} is committed but its change event could not be queued: {error}",
                document["version"]
            );
        }
        Ok(document.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::params::parse;

    #[test]
    fn archive_and_restore_persist_across_reopen_and_keep_versions_monotonic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session-archive.json");
        let archive = SessionArchive::open(Some(path.clone()), None);
        assert_eq!(archive.get(), json!({"version":0,"archived":{}}));

        let doc = archive
            .set(parse(json!({"sessionId":"a","archived":true})).unwrap())
            .unwrap();
        assert_eq!(doc["version"], 1);
        assert!(doc["archived"]["a"].as_i64().unwrap() > 0);
        // Idempotent: archiving again changes nothing.
        assert_eq!(
            archive
                .set(parse(json!({"sessionId":"a","archived":true})).unwrap())
                .unwrap(),
            doc
        );
        archive
            .set(parse(json!({"sessionId":"b","archived":true})).unwrap())
            .unwrap();

        let reopened = SessionArchive::open(Some(path.clone()), None);
        assert_eq!(reopened.get(), archive.get());
        assert_eq!(reopened.get()["version"], 2);

        let doc = reopened
            .set(parse(json!({"sessionId":"a","archived":false})).unwrap())
            .unwrap();
        assert_eq!(doc["version"], 3);
        assert!(doc["archived"].get("a").is_none());
        assert!(doc["archived"].get("b").is_some());
        assert_eq!(
            SessionArchive::open(Some(path), None).get()["archived"],
            json!({"b": doc["archived"]["b"]})
        );
    }

    #[test]
    fn invalid_requests_and_documents_change_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session-archive.json");
        let archive = SessionArchive::open(Some(path.clone()), None);
        for params in [
            Value::Null,
            json!({}),
            json!({"sessionId":"a"}),
            json!({"sessionId":"a","archived":"yes"}),
            json!({"sessionId":"","archived":true}),
            json!({"sessionId":"a\nb","archived":true}),
            json!({"sessionId":"x".repeat(MAX_ID_BYTES + 1),"archived":true}),
        ] {
            assert!(archive.set(parse(params).unwrap()).is_err());
        }
        assert!(!path.exists());
        assert_eq!(archive.get()["version"], 0);

        std::fs::write(
            &path,
            br#"{"version":4,"archived":{"ok":5,"bad":"x","":7}}"#,
        )
        .unwrap();
        assert_eq!(
            SessionArchive::open(Some(path.clone()), None).get(),
            json!({"version":4,"archived":{"ok":5}})
        );
        std::fs::write(&path, b"[]").unwrap();
        assert_eq!(
            SessionArchive::open(Some(path), None).get(),
            json!({"version":0,"archived":{}})
        );
    }

    #[test]
    fn memory_only_archive_still_works_for_the_running_hub() {
        let archive = SessionArchive::open(None, None);
        let doc = archive
            .set(parse(json!({"sessionId":"live","archived":true})).unwrap())
            .unwrap();
        assert_eq!(doc["version"], 1);
        assert!(archive.get()["archived"].get("live").is_some());
    }

    #[test]
    fn set_many_is_one_validated_change_and_undoable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session-archive.json");
        let archive = SessionArchive::open(Some(path.clone()), None);
        archive
            .set(parse(json!({"sessionId":"a","archived":true})).unwrap())
            .unwrap();
        for params in [
            json!({"sessionIds":["b"]}),
            json!({"sessionIds":"b","archived":true}),
            json!({"sessionIds":["b", ""],"archived":true}),
            json!({"sessionIds":["b", 7],"archived":true}),
            json!({"sessionIds":vec!["x"; MAX_BULK + 1],"archived":true}),
        ] {
            assert!(archive.set_many(params).is_err());
        }
        assert_eq!(
            archive.get()["version"],
            1,
            "a refused batch changes nothing"
        );
        let (doc, changed) = archive
            .set_many(json!({"sessionIds":["a","b","c","b"],"archived":true}))
            .unwrap();
        assert_eq!(doc["version"], 2, "one bump for the whole batch");
        assert_eq!(changed, vec!["b".to_owned(), "c".to_owned()]);
        let (same, none) = archive
            .set_many(json!({"sessionIds":["b","c"],"archived":true}))
            .unwrap();
        assert!(none.is_empty());
        assert_eq!(same["version"], 2);
        // Undo with the returned ids.
        let (doc, _) = archive
            .set_many(json!({"sessionIds":changed,"archived":false}))
            .unwrap();
        assert_eq!(doc["version"], 3);
        assert_eq!(
            doc["archived"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            vec!["a"]
        );
        assert_eq!(SessionArchive::open(Some(path), None).get(), doc);
    }
}
