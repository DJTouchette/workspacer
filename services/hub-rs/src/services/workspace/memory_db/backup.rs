//! Backups of `memory.db`: a whole copy of it, as a file of its own. Put in the
//! place of a lost `memory.db` it works as it is.
//!
//! Written like a backup of the chats (`claudemon::store::chats::backup`): under
//! another name, synced, read back and compared, and only then named.
//!
//! **Restoring** adds what is not here. What is here stays as it is, a note that
//! was replaced since is not brought back beside its replacement, and one that
//! was forgotten stays forgotten.
use super::{MemoryDb, State, VERSION};
use anyhow::{Context as _, Result, bail, ensure};
use claudemon::store::chats::backup::{make_whole, new_partial};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use sha2::Digest as _;
use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

/// What is remembered; the rest of the file is about it.
const TABLES: [&str; 6] = [
    "shared_notes",
    "lookout_notes",
    "lookout_recaps",
    "lookout_said",
    "lookout_heard",
    "lookout_cursor",
];

#[derive(Debug, PartialEq, Eq)]
pub struct BackedUp {
    pub path: PathBuf,
    /// Those that are not forgotten.
    pub notes: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Restored {
    pub added: u64,
    /// Here already, or replaced or forgotten since.
    pub there: u64,
    /// There are as many as can be.
    pub left_out: u64,
}

/// How many rows a table has, and a digest of them.
type Sum = (u64, Vec<u8>);

fn sums(conn: &Connection) -> Result<Vec<Sum>> {
    TABLES
        .iter()
        .map(|table| {
            let mut rows = conn.prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))?;
            let columns = rows.column_count();
            let (mut count, mut digest) = (0, sha2::Sha256::new());
            let mut rows = rows.query([])?;
            while let Some(row) = rows.next()? {
                count += 1;
                for column in 0..columns {
                    digest.update(format!("{:?};", row.get_ref(column)?));
                }
            }
            Ok((count, digest.finalize().to_vec()))
        })
        .collect()
}

/// All of `from` as it is now, in memory.
fn copy_of(from: &Connection) -> Result<Connection> {
    let mut copy = Connection::open_in_memory()?;
    let all = rusqlite::backup::Backup::new(from, &mut copy)?;
    match all.step(-1)? {
        rusqlite::backup::StepResult::Done => {}
        _ => bail!("the file is in use"),
    }
    drop(all);
    Ok(copy)
}

fn read_only(path: &Path) -> Result<Connection> {
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?)
}

/// Whether `path` is a backup of the saved notes, or a copy of a `memory.db`.
pub fn is_one(path: &Path) -> bool {
    read_only(path).is_ok_and(|conn| {
        conn.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'shared_notes'")
            .and_then(|mut found| found.exists([]))
            .unwrap_or(false)
    })
}

/// The unfinished file of a backup that failed goes.
struct Unfinished(PathBuf);
impl Drop for Unfinished {
    fn drop(&mut self) {
        // Gone already when it was finished.
        let _ = std::fs::remove_file(&self.0);
    }
}

impl MemoryDb {
    /// How many backups were taken in since this was opened: whoever holds some
    /// of it in memory has to look again after one.
    pub fn restored(&self) -> u64 {
        self.restored.load(Ordering::Acquire)
    }

    /// Write all that is remembered to a new file in `folder`, which is there.
    /// `None` when there is nothing.
    pub fn back_up(&self, folder: &Path) -> Result<Option<BackedUp>> {
        let copy = {
            let held = self.held();
            if let Some(why) = held
                .files
                .iter()
                .find_map(super::files::Source::out_of_reach)
            {
                bail!("not all of them can be read: {why}");
            }
            // Nobody waits for the folder, which can be on another computer.
            match &held.state {
                State::Open(conn) => copy_of(conn)?,
                State::Closed { why, .. } => bail!("they cannot be read: {why}"),
            }
        };
        let before = sums(&copy)?;
        if before.iter().all(|(rows, _)| *rows == 0) {
            return Ok(None);
        }
        let notes: i64 = copy.query_row(
            "SELECT (SELECT COUNT(*) FROM shared_notes)
                  + (SELECT COUNT(*) FROM lookout_notes one WHERE forgotten_at IS NULL
                       AND NOT EXISTS (SELECT 1 FROM lookout_notes later
                         WHERE later.supersedes = one.id AND later.forgotten_at IS NULL))",
            [],
            |r| r.get(0),
        )?;
        let own = uuid::Uuid::new_v4().simple().to_string();
        let path = folder.join(format!(
            "workspacer-notes-{}-{}.db",
            chrono::Utc::now().format("%Y-%m-%d-%H%M%S"),
            &own[..8]
        ));
        let new = new_partial(&path)?;
        let _unfinished = Unfinished(new.clone());
        let name = new
            .to_str()
            .context("the folder has a name that is not text")?;
        copy.execute("VACUUM INTO ?1", [name])?;
        make_whole(&path, &mut |written| {
            let back = read_only(written)?;
            let sound: String = back.query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))?;
            ensure!(sound == "ok", "{sound}");
            ensure!(sums(&back)? == before, "a note is not the same");
            Ok(())
        })?;
        Ok(Some(BackedUp {
            path,
            notes: notes.unsigned_abs(),
        }))
    }

    /// Add what the backup `path` has and is not here: all of it or, on an
    /// error, nothing.
    pub fn restore(&self, path: &Path) -> Result<Restored> {
        // Read before anybody has to wait, and closed: it may be this very file.
        let from = copy_of(&read_only(path)?)?;
        let version: i64 = from.pragma_query_value(None, "user_version", |r| r.get(0))?;
        ensure!(
            version <= VERSION,
            "it was written by a newer version of Workspacer"
        );
        let sound: String = from.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        ensure!(version > 0 && sound == "ok", "the file is damaged");
        let mut held = self.held();
        if let Some(why) = held
            .files
            .iter()
            .find_map(super::files::Source::out_of_reach)
        {
            bail!("the notes that are here cannot be read: {why}");
        }
        let restores: Vec<_> = held.files.iter().map(|file| file.reader.restore).collect();
        ensure!(!restores.is_empty(), "nothing here keeps notes");
        let restored = Self::with_held(&mut held, true, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut restored = Restored::default();
            for restore in restores {
                restore(&tx, &from, &mut restored)?;
            }
            tx.commit()?;
            Ok(restored)
        })?;
        // While nobody else can write.
        self.restored.fetch_add(1, Ordering::Release);
        Ok(restored)
    }
}
