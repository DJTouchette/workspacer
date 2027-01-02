//! The notes agents share, about the user and about a project, as Settings
//! lists them
//! (`memory.list`). The hub keeps them and agents write them; this client
//! only reads and deletes them (`memory.forget`).
use serde::Deserialize;

use crate::kernel::Provider;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Note {
    pub id: String,
    /// Its topic.
    pub key: String,
    pub text: String,
    /// Milliseconds since the epoch.
    pub at: i64,
    /// The Provider whose agent wrote it.
    pub provider: String,
}

impl Note {
    /// `Claude · Yesterday`.
    pub fn written(&self, now: i64) -> String {
        let provider = Provider::from(self.provider.as_str());
        format!(
            "{} · {}",
            provider.label(),
            crate::conversation::timing::day_label(self.at, now)
        )
    }
}

/// One project's notes, newest first.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ProjectNotes {
    /// Its folder on the hub's machine.
    pub project: String,
    pub notes: Vec<Note>,
}

/// A `memory.list` answer, the project written to last first.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct ProjectMemory {
    /// Those about the user, which every project's sessions read. None from a
    /// hub of before there were any.
    #[serde(default)]
    pub user: Vec<Note>,
    pub projects: Vec<ProjectNotes>,
    /// What is wrong with them, if anything: a file that could not be read.
    #[serde(default)]
    pub problem: String,
}
