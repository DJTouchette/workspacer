//! Hub-owned "looked at up to" marks: when a client last looked at each
//! session's chat, so every client puts its "New" line in the same place.
//!
//! Not [`super::session_seen`], which says that a turn ENDED unopened: a chat
//! also gains messages in the middle of a turn, and opening it clears that
//! mark. This one is a time, and only moves forward. It is shared VIEW state
//! and never starts, stops or changes a session.
//!
//! A client reads a session's mark when it opens the chat, before it sends its
//! own (`sessionRead.get {sessionId}`), and sends one while the chat is looked
//! at (`sessionRead.mark {sessionId, at}`). Every advance is persisted and
//! published as `sessionRead.changed {sessionId, at}`: one session's mark, not
//! the whole document, since a chat being read moves its own often.
use crate::{Handle, protocol::Event, runtime::params::lenient};
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, sync::Mutex};
use workspacer_kernel::SessionId;

use super::session_seen::valid_id;

/// `sessionRead.get` and `sessionRead.mark` parameters.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Read {
    #[serde(deserialize_with = "lenient")]
    pub session_id: Option<SessionId>,
    /// `mark` only: the newest time the client has on screen (ms). A linked
    /// machine's clock may run ahead of this hub's.
    #[serde(deserialize_with = "lenient")]
    pub at: Option<i64>,
}

/// Upper bound on marks; past it the oldest go first.
pub const MAX_READ: usize = 10_000;
/// How far ahead of this hub's clock a client's time may be.
const MAX_AHEAD_MS: i64 = 24 * 60 * 60 * 1000;

pub struct SessionRead {
    marks: Mutex<BTreeMap<String, i64>>,
    path: Option<PathBuf>,
    hub: Option<Handle>,
}

/// Over the cap, the marks set longest ago go.
fn bound(marks: &mut BTreeMap<String, i64>) {
    while marks.len() > MAX_READ {
        let oldest = marks.iter().min_by_key(|(_, at)| **at);
        let Some(id) = oldest.map(|(id, _)| id.clone()) else {
            return;
        };
        marks.remove(&id);
    }
}

impl SessionRead {
    pub fn open(path: Option<PathBuf>, hub: Option<Handle>) -> Self {
        let mut marks = BTreeMap::new();
        if let Some(path) = &path {
            match std::fs::read(path) {
                Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                    Ok(value) => marks.extend(
                        value["read"]
                            .as_object()
                            .into_iter()
                            .flatten()
                            .filter(|(id, _)| valid_id(id))
                            .filter_map(|(id, at)| Some((id.clone(), at.as_i64()?))),
                    ),
                    Err(e) => eprintln!("session read: persisted marks are invalid: {e}"),
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => eprintln!("session read: could not read persisted marks: {e}"),
            }
        }
        bound(&mut marks);
        Self {
            marks: Mutex::new(marks),
            path,
            hub,
        }
    }

    /// `{sessionId, at}`; `at` is null for a session no client has looked at.
    pub fn get(&self, params: &Read) -> Result<Value> {
        let id = id_of(params)?;
        let at = self.marks.lock().unwrap().get(id).copied();
        Ok(json!({"sessionId": id, "at": at}))
    }

    /// The user is looking at this session's chat: everything in it up to now
    /// has been seen. Answers the mark as it stands.
    pub fn mark(&self, params: &Read) -> Result<Value> {
        self.mark_at(params, chrono::Utc::now().timestamp_millis())
    }

    fn mark_at(&self, params: &Read, now: i64) -> Result<Value> {
        let id = id_of(params)?;
        let at = params
            .at
            .map_or(now, |at| at.clamp(now, now + MAX_AHEAD_MS));
        let mut marks = self.marks.lock().unwrap();
        if let Some(held) = marks.get(id).filter(|held| **held >= at) {
            return Ok(json!({"sessionId": id, "at": held}));
        }
        let mut next = marks.clone();
        next.insert(id.to_owned(), at);
        bound(&mut next);
        self.save(&next)?;
        *marks = next;
        let mark = json!({"sessionId": id, "at": at});
        if let Some(hub) = &self.hub
            && let Err(error) = hub.publish(Event::new("sessionRead.changed", "hub", mark.clone()))
        {
            eprintln!(
                "session read: a mark is saved but its change event could not be queued: {error}"
            );
        }
        Ok(mark)
    }

    /// The session was deleted for good. Whether it had a mark.
    pub fn forget(&self, id: &str) -> Result<bool> {
        let mut marks = self.marks.lock().unwrap();
        let mut next = marks.clone();
        if next.remove(id).is_none() {
            return Ok(false);
        }
        self.save(&next)?;
        *marks = next;
        Ok(true)
    }

    fn save(&self, marks: &BTreeMap<String, i64>) -> Result<()> {
        if let Some(path) = &self.path {
            crate::services::platform::atomic_json(path, &json!({"read": marks}), false)?;
        }
        Ok(())
    }
}

fn id_of(params: &Read) -> Result<&str> {
    match params.session_id.as_ref().map(SessionId::as_str) {
        Some(id) if valid_id(id) => Ok(id),
        _ => bail!("sessionRead requires a valid {{ sessionId }}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::params::parse;

    fn read(value: Value) -> Read {
        parse(value).unwrap()
    }

    #[test]
    fn a_mark_only_moves_forward_and_never_far_ahead() {
        let marks = SessionRead::open(None, None);
        let a = read(json!({"sessionId": "a"}));
        assert_eq!(
            marks.get(&a).unwrap(),
            json!({"sessionId": "a", "at": null})
        );
        assert_eq!(marks.mark_at(&a, 1_000).unwrap()["at"], 1_000);
        // An older time on screen is still looked at now.
        let old = read(json!({"sessionId": "a", "at": 5}));
        assert_eq!(marks.mark_at(&old, 2_000).unwrap()["at"], 2_000);
        // A linked machine's clock a little ahead counts; nonsense is held back.
        let ahead = read(json!({"sessionId": "a", "at": 9_000}));
        assert_eq!(marks.mark_at(&ahead, 3_000).unwrap()["at"], 9_000);
        assert_eq!(marks.mark_at(&a, 4_000).unwrap()["at"], 9_000, "not back");
        let nonsense = read(json!({"sessionId": "b", "at": i64::MAX}));
        assert_eq!(
            marks.mark_at(&nonsense, 1_000).unwrap()["at"],
            1_000 + MAX_AHEAD_MS
        );
        assert!(marks.get(&read(json!({}))).is_err());
        assert!(marks.mark(&read(json!({"sessionId": ""}))).is_err());
    }

    #[test]
    fn a_deleted_session_loses_its_mark_once_that_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("data");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("session-read.json");
        let linked = read(json!({"sessionId": "hub:studio/a"}));
        let marks = SessionRead::open(Some(path.clone()), None);
        marks.mark_at(&linked, 7).unwrap();
        // A folder that cannot be written keeps the mark for the next try.
        std::fs::remove_dir_all(&folder).unwrap();
        std::fs::write(&folder, "").unwrap();
        assert!(marks.forget("hub:studio/a").is_err());
        std::fs::remove_file(&folder).unwrap();
        std::fs::create_dir(&folder).unwrap();
        assert!(marks.forget("hub:studio/a").unwrap());
        assert!(!marks.forget("hub:studio/a").unwrap());
        let reopened = SessionRead::open(Some(path), None);
        assert_eq!(reopened.get(&linked).unwrap()["at"], Value::Null);
    }

    #[test]
    fn marks_persist_and_a_bad_file_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session-read.json");
        let a = read(json!({"sessionId": "a"}));
        SessionRead::open(Some(path.clone()), None)
            .mark_at(&a, 7)
            .unwrap();
        let reopened = SessionRead::open(Some(path.clone()), None);
        assert_eq!(reopened.get(&a).unwrap()["at"], 7);
        std::fs::write(&path, br#"{"read":{"a":"x","":1,"b":3}}"#).unwrap();
        let mended = SessionRead::open(Some(path.clone()), None);
        assert_eq!(mended.get(&a).unwrap()["at"], Value::Null);
        let b = read(json!({"sessionId": "b"}));
        assert_eq!(mended.get(&b).unwrap()["at"], 3);
        std::fs::write(&path, b"no").unwrap();
        assert_eq!(
            SessionRead::open(Some(path), None).get(&b).unwrap()["at"],
            Value::Null
        );
    }

    #[test]
    fn the_oldest_marks_go_first() {
        let mut marks: BTreeMap<_, _> = (0..MAX_READ as i64 + 2)
            .map(|n| (format!("s{n}"), n))
            .collect();
        bound(&mut marks);
        assert_eq!(marks.len(), MAX_READ);
        assert!(!marks.contains_key("s0") && !marks.contains_key("s1"));
    }
}
