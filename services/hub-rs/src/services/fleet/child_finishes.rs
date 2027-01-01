//! What a parent is still owed about its children, saved so that a restart
//! of the hub (a crash, an update, the app closed and opened) loses nothing:
//! which children were working, and which finished without their parent having
//! been told. [`super::wakes`] keeps it and delivers from it.
use super::lookout::reports;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf};

/// Said of a child the user stopped.
pub(crate) const STOPPED_BY_USER: &str = "stopped by the user: do not restart it unless asked";
/// Said of a child that was working when the app, or the hub, went away.
pub(crate) const INTERRUPTED: &str = "interrupted when the app closed";

/// A dispatched worker whose user moved it to another agent; the new session's
/// id follows.
pub(crate) const SWITCHED: &str = "its user switched it to another agent there: ";

const PROCESS_ENDED: &str = "its process ended: ";

/// Most children kept, and for how long: a parent nobody returns to.
const MAX: usize = 500;
const KEPT_MS: i64 = 14 * 24 * 60 * 60 * 1000;

/// One child whose parent has yet to hear how its work ended.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Owed {
    pub parent: String,
    pub label: String,
    pub cwd: String,
    /// When it was last seen working, or finishing.
    pub at: i64,
    /// It finished; otherwise it was still working.
    pub finished: bool,
    /// It was working when a hub before this one stopped, and is not running.
    pub interrupted: bool,
    /// How its session ended, when it ended rather than went idle.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended: Option<String>,
    /// Its parent refused it too often. Told when that parent next runs, but
    /// nobody else waits for it.
    #[serde(skip)]
    pub gave_up: bool,
}

impl Owed {
    /// A row to report it from when the hub has none: a session of an earlier
    /// run is only in the engine's history.
    pub fn row(&self, id: &str) -> Value {
        let mut row = json!({"sessionId":id,"label":self.label,"cwd":self.cwd,
            "ambientState":"idle","lastActivity":self.at});
        if self.parent == reports::PARENT {
            row[reports::MARK] = true.into();
        } else {
            row["parentSessionId"] = self.parent.clone().into();
        }
        row
    }
}

pub(super) type Children = BTreeMap<String, Owed>;

/// Where [`Children`] are saved. Without a path (tests), nowhere.
#[derive(Default)]
pub(super) struct Ledger {
    path: Option<PathBuf>,
    saved: std::sync::Mutex<Children>,
}

impl Ledger {
    /// Open `path` and read what an earlier run left there. A file that
    /// cannot be read starts empty: it only costs what it held.
    pub fn open(path: PathBuf) -> (Self, Children) {
        let read: Children = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
                .and_then(|value| serde_json::from_value(value["children"].clone()))
                .unwrap_or_else(|error| {
                    eprintln!("the children waiting to be reported could not be read: {error}");
                    Children::new()
                }),
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    eprintln!("the children waiting to be reported could not be read: {error}");
                }
                Children::new()
            }
        };
        let ledger = Self {
            path: Some(path),
            saved: std::sync::Mutex::new(read.clone()),
        };
        (ledger, read)
    }

    /// Save `children` if they changed since the last save. Blocks.
    pub fn save(&self, children: Children) {
        let Some(path) = &self.path else { return };
        let mut saved = self.saved.lock().unwrap();
        if *saved == children {
            return;
        }
        let document = json!({"version":1,"children":children});
        match crate::services::platform::atomic_json(path, &document, true) {
            Ok(()) => *saved = children,
            Err(error) => {
                eprintln!("the children waiting to be reported could not be saved: {error:#}")
            }
        }
    }
}

/// Drop what is too old, and the oldest past [`MAX`].
pub(super) fn trim(children: &mut Children, now: i64) {
    children.retain(|_, owed| now.saturating_sub(owed.at) < KEPT_MS);
    while children.len() > MAX {
        let oldest = children.iter().min_by_key(|(_, owed)| owed.at);
        let Some(id) = oldest.map(|(id, _)| id.clone()) else {
            return;
        };
        children.remove(&id);
    }
}

/// Whether `words` say how a session ended, rather than what it reached.
pub(super) fn is_ending(words: &str) -> bool {
    [STOPPED_BY_USER, INTERRUPTED, SWITCHED, PROCESS_ENDED]
        .iter()
        .any(|ending| words.starts_with(ending))
}

/// How a session that is over ended, in the words agents are told: by the
/// user, or by itself. `None` when something else stopped it.
pub(crate) fn ending(row: &Value, by_user: bool) -> Option<String> {
    if by_user {
        return Some(STOPPED_BY_USER.into());
    }
    let reason = crate::services::sessions::row::SessionRow::new(row).exit_reason()?;
    Some(format!("{PROCESS_ENDED}{}", one_segment(reason)))
}

/// `text` as one segment of a wake's line: flat, short, and without the dash
/// that separates segments.
pub(super) fn one_segment(text: &str) -> String {
    let flat = super::progress::flatten_note(text);
    super::fleet_messages::clip(&flat.replace(" — ", " - ").replace(" – ", " - "), 200, "…")
}
