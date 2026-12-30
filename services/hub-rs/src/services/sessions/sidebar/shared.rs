//! What every client of this hub shares about its sidebar besides the lists
//! themselves: whether the first tidy was answered, and which finished
//! children the user cleared. Also `view`, which only clients from before the
//! sidebar was one list read or choose: they show Status or Triage by it.
//!
//! View state only, like the archive: it never starts, stops or changes a
//! session. `{version, view, firstTidyDecided, cleared: {key: mark}}`; `view`
//! is told as `triage` until a client chooses one. Every accepted change bumps `version`,
//! persists, and publishes the whole document as `sidebar.settingsChanged`.
use crate::{Handle, protocol::Event};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, sync::Mutex};
use workspacer_kernel::sidebar::{ClearMark, MAX_CLEARED, remember_clear};

/// How an older client groups its list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum View {
    /// By what each agent is doing.
    Status,
    /// By the user's own pins, Later and Done, then what needs them.
    Triage,
}

/// `sidebar.set` parameters: only what is named changes.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Set {
    pub view: Option<View>,
    pub first_tidy_decided: Option<bool>,
    /// Apply `view` only while no client has chosen one: how a client hands
    /// over the choice it used to keep for itself.
    pub if_unset: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Document {
    pub version: i64,
    pub view: Option<View>,
    pub first_tidy_decided: bool,
    pub cleared: BTreeMap<String, ClearMark>,
}

pub struct Shared {
    document: Mutex<Document>,
    path: Option<PathBuf>,
    hub: Option<Handle>,
}

/// `document` as clients read it. A client that offers both views shows its own
/// default while none is chosen, which was Status: it is told the list every
/// newer one shows. What is stored stays unchosen.
fn told(document: &Document) -> Value {
    let mut out = json!(document);
    out["view"] = json!(document.view.unwrap_or(View::Triage));
    out
}

/// Longest clear key kept: two session-sized ids and their punctuation.
const MAX_KEY_BYTES: usize = 1024;

pub(crate) fn valid_key(key: &str) -> bool {
    (key.starts_with("session:") || key.starts_with("agent:["))
        && key.len() <= MAX_KEY_BYTES
        && !key.chars().any(char::is_control)
}

impl Shared {
    pub fn open(path: Option<PathBuf>, hub: Option<Handle>) -> Self {
        let mut document = Document::default();
        if let Some(path) = &path {
            match std::fs::read(path) {
                Ok(bytes) => match serde_json::from_slice::<Document>(&bytes) {
                    Ok(held) => document = held,
                    Err(_) => {
                        eprintln!("sidebar: persisted document is invalid; starting empty")
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => eprintln!("sidebar: could not read persisted document: {e}"),
            }
        }
        document.version = document.version.clamp(0, 1 << 52);
        document.cleared.retain(|key, _| valid_key(key));
        Self {
            document: Mutex::new(document),
            path,
            hub,
        }
    }

    pub fn document(&self) -> Document {
        self.document.lock().unwrap().clone()
    }

    pub fn get(&self) -> Value {
        told(&self.document())
    }

    pub fn set(&self, params: Set) -> Result<Value> {
        if params.view.is_none() && params.first_tidy_decided.is_none() {
            bail!("sidebar.set requires {{ view }} or {{ firstTidyDecided }}");
        }
        self.change(|document| {
            if let Some(view) = params.view
                && (document.view.is_none() || !params.if_unset)
            {
                document.view = Some(view);
            }
            if let Some(decided) = params.first_tidy_decided {
                document.first_tidy_decided = decided;
            }
        })?;
        Ok(self.get())
    }

    /// Remember these clears.
    pub(super) fn clear(&self, marks: Vec<(String, ClearMark)>) -> Result<bool> {
        self.change(|document| {
            for (key, mark) in marks {
                if document.cleared.len() >= MAX_CLEARED && document.cleared.contains_key(&key) {
                    document.cleared.remove(&key);
                }
                remember_clear(&mut document.cleared, key, mark);
            }
        })
    }

    /// Forget these clears: brought back, or at work again.
    pub(super) fn lift(&self, keys: &[String]) -> Result<bool> {
        self.change(|document| {
            for key in keys {
                document.cleared.remove(key);
            }
        })
    }

    fn change(&self, edit: impl FnOnce(&mut Document)) -> Result<bool> {
        let mut document = self.document.lock().unwrap();
        let mut next = document.clone();
        edit(&mut next);
        if next == *document {
            return Ok(false);
        }
        next.version += 1;
        if let Some(path) = &self.path {
            crate::services::platform::atomic_json(path, &json!(next), false)?;
        }
        *document = next;
        if let Some(hub) = &self.hub
            && let Err(error) = hub.publish(Event::new(
                workspacer_kernel::events::SIDEBAR_SETTINGS_CHANGED,
                "hub",
                told(&document),
            ))
        {
            eprintln!(
                "sidebar: version {} is committed but its change event could not be queued: {error}",
                document.version
            );
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_persist_and_a_hand_over_never_replaces_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sidebar.json");
        let shared = Shared::open(Some(path.clone()), None);
        assert_eq!(shared.get()["view"], "triage");
        assert_eq!(shared.document().view, None, "not a choice anybody made");
        let hand_over = |view| Set {
            view: Some(view),
            if_unset: true,
            ..Set::default()
        };
        shared.set(hand_over(View::Triage)).unwrap();
        assert_eq!(
            shared.set(hand_over(View::Status)).unwrap()["view"],
            "triage"
        );
        assert_eq!(shared.document().version, 1);
        shared
            .set(Set {
                view: Some(View::Status),
                first_tidy_decided: Some(true),
                ..Set::default()
            })
            .unwrap();
        assert!(shared.set(Set::default()).is_err());
        let mark = ClearMark {
            cleared_at_ms: 5,
            ..ClearMark::default()
        };
        assert!(shared.clear(vec![("session:a".into(), mark)]).unwrap());
        let reopened = Shared::open(Some(path.clone()), None);
        assert_eq!(reopened.document(), shared.document());
        assert!(reopened.lift(&["session:a".into()]).unwrap());
        assert!(!reopened.lift(&["session:a".into()]).unwrap());
        std::fs::write(&path, "{\"view\":\"nonsense\"}").unwrap();
        assert_eq!(
            Shared::open(Some(path), None).document(),
            Document::default()
        );
    }
}
