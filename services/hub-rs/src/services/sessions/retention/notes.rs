//! The saved notes (`memory.db`) in the backups: "Back up now" writes them to a
//! file of their own beside the chats', and an import takes either.
use super::words;
use crate::services::workspace::memory_db::{MemoryDb, backup};
use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

/// How long a call waits for them. They are small, but the folder can be on a
/// computer that does not answer.
const WAIT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct Notes {
    db: Option<Arc<MemoryDb>>,
    /// What came of the last backup or import since the start, in words.
    told: Arc<Mutex<Value>>,
}

impl Notes {
    pub(super) fn new(db: Option<Arc<MemoryDb>>) -> Self {
        Self {
            db,
            told: Default::default(),
        }
    }

    /// The line to show, if there is one.
    pub(super) fn told(&self) -> Option<Value> {
        Some(self.told.lock().unwrap().clone()).filter(|line| !line.is_null())
    }

    pub(super) fn at_work(&self) -> bool {
        self.told.lock().unwrap()["tone"] == "loading"
    }

    /// Do `work` and tell its line, or why it failed after `failed`. Returns when
    /// it is done or takes long; an error only when it did not begin.
    async fn run(
        &self,
        doing: &str,
        failed: &'static str,
        work: impl FnOnce(&MemoryDb) -> Result<Value> + Send + 'static,
    ) -> Result<()> {
        let db = self.db.clone().context("This hub keeps no notes.")?;
        {
            let mut told = self.told.lock().unwrap();
            if told["tone"] == "loading" {
                bail!("The notes are still being written or read. Try again in a moment.");
            }
            *told = json!({"text": doing, "tone": "loading"});
        }
        let told = self.told.clone();
        let done = tokio::task::spawn_blocking(move || {
            let work = std::panic::AssertUnwindSafe(|| work(&db));
            let line = match std::panic::catch_unwind(work) {
                Ok(Ok(line)) => line,
                Ok(Err(error)) => json!({"text": format!("{failed}: {error:#}."), "tone": "error"}),
                Err(_) => json!({"text": format!("{failed}."), "tone": "error"}),
            };
            *told.lock().unwrap() = line;
        });
        let _ = tokio::time::timeout(WAIT, done).await;
        Ok(())
    }

    pub(super) async fn back_up(&self, folder: PathBuf) -> Result<()> {
        if self.db.is_none() {
            return Ok(());
        }
        let work = move |db: &MemoryDb| {
            let now = chrono::Utc::now().timestamp_millis();
            Ok(words::notes_backed_up(db.back_up(&folder)?.as_ref(), now))
        };
        self.run(
            "Backing up the saved notes.",
            "The saved notes were not backed up",
            work,
        )
        .await
    }

    /// Take in `path` if that is a backup of notes; whether it is one.
    pub(super) async fn import(&self, path: PathBuf) -> Result<bool> {
        let file = path.clone();
        if !tokio::task::spawn_blocking(move || backup::is_one(&file)).await? {
            return Ok(false);
        }
        let work = move |db: &MemoryDb| {
            let now = chrono::Utc::now().timestamp_millis();
            Ok(words::notes_imported(&db.restore(&path)?, now))
        };
        self.run(
            "Importing the saved notes.",
            "The saved notes were not imported",
            work,
        )
        .await?;
        Ok(true)
    }
}
