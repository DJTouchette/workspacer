//! What a hub remembers of its moves: one file for each part it can play
//! (source, target, driver), a folder of temporary data for each open move,
//! and the marks on the sessions' rows.
//!
//! A row is on disk before the thing it says is done, so that a restart finds
//! out what may have happened.
use super::super::remote_dispatch::{Journal, now};
use crate::services::{platform::blocking, sessions::snapshots::SnapshotEnricher};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};
use tokio::sync::mpsc;

/// How long temporary data and an unfinished move are kept.
pub(super) const EXPIRES_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Finished rows kept, for the marks they put on sessions.
const FINISHED: usize = 500;

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The session a mark names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Elsewhere {
    /// The link to its hub; `None` when that hub is not one of this hub's
    /// links.
    pub hub: Option<String>,
    pub session_id: String,
    pub at: i64,
}

/// A session here whose folder is copied to another machine.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Source {
    pub id: String,
    /// The credential that opened it; empty for this hub's own user.
    pub owner: String,
    pub session_id: String,
    pub at: i64,
    pub packed: Option<Packed>,
    /// Set once: the session was marked, or was found changed.
    pub released: Option<Released>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Packed {
    pub folder: PathBuf,
    pub digest: String,
    /// The session's last turn when its folder was packed.
    pub turn: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Released {
    ContinuedOn(Elsewhere),
    Changed,
}

/// Work that arrives here from another machine.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Target {
    pub id: String,
    pub owner: String,
    pub at: i64,
    pub project: PathBuf,
    pub digest: String,
    /// How large the data file is.
    pub size: u64,
    /// The session it continues.
    pub from: Elsewhere,
    pub arrived: Option<Arrived>,
    /// Fixed before the first launch with it.
    pub session_id: Option<String>,
    pub started: bool,
    /// It started, but may not have got its notes: they are kept here.
    #[serde(default)]
    pub untold: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Arrived {
    /// The worktree, and the folder in it that the session was in.
    pub worktree: PathBuf,
    pub folder: PathBuf,
    #[serde(default)]
    pub subfolder_missing: bool,
    pub branch: String,
    pub digest: String,
    /// [`super::traces`] when this hub last did something there.
    pub traces: Option<String>,
    pub executable_bits_lost: u64,
    /// Why the project's setup commands failed; empty when they did not.
    pub setup: Option<String>,
}

impl Target {
    pub fn keeps_data(&self) -> bool {
        !self.started || self.untold && !expired(self.at)
    }
}

/// The two parts a hub can play, and their temporary data.
pub(super) struct Store {
    pub source: Journal<Source>,
    pub target: Journal<Target>,
    directory: PathBuf,
}

impl Store {
    pub fn open(directory: &Path) -> anyhow::Result<Self> {
        private_folder(directory)?;
        Ok(Self {
            source: Journal::open(directory.join("source.json"), |row: &Source| {
                Ok(row.id.clone())
            })?,
            target: Journal::open(directory.join("target.json"), |row: &Target| {
                Ok(row.id.clone())
            })?,
            directory: directory.to_owned(),
        })
    }

    /// Where move `id` keeps its data. Checked ids only: it is a file name.
    pub fn data(&self, part: &str, id: &str) -> PathBuf {
        self.directory.join(part).join(id)
    }

    pub fn make_data(&self, part: &str, id: &str) -> anyhow::Result<PathBuf> {
        private_folder(&self.directory.join(part))?;
        let folder = self.data(part, id);
        private_folder(&folder)?;
        Ok(folder)
    }

    pub fn remove_data(&self, part: &str, id: &str) -> anyhow::Result<()> {
        match blocking(|| std::fs::remove_dir_all(self.data(part, id))) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// Remove the data no open row has: a crash came between the two.
    pub fn sweep(&self) {
        for part in ["source", "target"] {
            let Ok(entries) = std::fs::read_dir(self.directory.join(part)) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let open = match part {
                    "source" => self
                        .source
                        .get(&name)
                        .is_some_and(|row| row.released.is_none()),
                    _ => self.target.get(&name).is_some_and(|row| row.keeps_data()),
                };
                if !open && let Err(error) = self.remove_data(part, &name) {
                    tracing::warn!(%error, "the data of a finished move was not removed");
                }
            }
        }
    }
}

fn private_folder(folder: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)
}

/// Drop the oldest finished rows above [`FINISHED`].
pub(super) fn keep_newest<T>(
    rows: &mut BTreeMap<String, T>,
    finished: impl Fn(&T) -> bool,
    at: impl Fn(&T) -> i64,
) {
    let mut done: Vec<_> = rows
        .iter()
        .filter(|(_, row)| finished(row))
        .map(|(id, row)| (at(row), id.clone()))
        .collect();
    done.sort_unstable();
    for (_, id) in done.iter().rev().skip(FINISHED) {
        rows.remove(id);
    }
}

pub(super) fn expired(at: i64) -> bool {
    now() - at > EXPIRES_MS
}

/// `continuedOn` and `movedFrom` (`{hub, sessionId, at}`) on the rows of the
/// sessions that were moved, and of those that go on with their work.
pub(crate) struct Marks {
    rows: Mutex<BTreeMap<String, Value>>,
    changed: mpsc::UnboundedSender<String>,
    changes: Mutex<Option<mpsc::UnboundedReceiver<String>>>,
}

impl Default for Marks {
    fn default() -> Self {
        let (changed, changes) = mpsc::unbounded_channel();
        Self {
            rows: Mutex::default(),
            changed,
            changes: Mutex::new(Some(changes)),
        }
    }
}

impl Marks {
    pub(super) fn load(&self, store: &Store) {
        for row in store.source.list() {
            self.source(&row);
        }
        for row in store.target.list() {
            self.target(&row);
        }
    }

    pub(super) fn source(&self, row: &Source) {
        if let Some(Released::ContinuedOn(to)) = &row.released {
            self.set(&row.session_id, "continuedOn", to);
        }
    }

    pub(super) fn target(&self, row: &Target) {
        if let (true, Some(session)) = (row.started, &row.session_id) {
            self.set(session, "movedFrom", &row.from);
        }
    }

    /// The latest move of a session is the one it shows.
    fn set(&self, session: &str, key: &str, value: &Elsewhere) {
        let mut rows = lock(&self.rows);
        let marks = rows.entry(session.to_owned()).or_insert_with(|| json!({}));
        if marks[key]["at"].as_i64().is_none_or(|at| at < value.at) {
            marks[key] = json!(value);
            let _ = self.changed.send(session.to_owned());
        }
    }

    /// The sessions whose marks changed, for the one task that publishes
    /// their rows again.
    pub(crate) fn take_changes(&self) -> Option<mpsc::UnboundedReceiver<String>> {
        lock(&self.changes).take()
    }
}

impl SnapshotEnricher for Marks {
    fn enrich_snapshot(&self, mut row: Value) -> Value {
        let rows = lock(&self.rows);
        let marks = row["sessionId"].as_str().and_then(|id| rows.get(id));
        if let (Some(marks), Some(row)) = (marks.and_then(Value::as_object), row.as_object_mut()) {
            row.extend(marks.clone());
        }
        row
    }
}
