//! The JSON files hubs kept their notes in before `memory.db`. They stay where
//! they are, as a backup, and for a hub of an earlier version the user may go
//! back to. It finds its notes there as they were and goes on writing them.
//!
//! - **Taken in once.** One transaction holds what a file gave and the file's
//!   digest, so a start that was cut off starts over and a later one does
//!   nothing.
//! - **Changed since**: an earlier hub ran on it. Which ids this hub saw in the
//!   file before tells what that hub added and what it forgot, and only that is
//!   taken over ([`Seen`]).
//! - **Forgotten here**: the note is taken out of the file as well
//!   ([`Source::settle`]), at the next start if this one ends before it.
//! - **Damaged**: left as it is, and said ([`Source::problem`]). One that cannot
//!   be read now, or has an unknown version, is tried again; until then its
//!   notes are out of reach rather than gone.
use super::AGAIN;
use anyhow::{Context as _, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use sha2::Digest as _;
use std::{
    collections::BTreeSet,
    io::{Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

/// Another hub's write takes less than this; an older temporary file is one it
/// never finished.
const ABANDONED: Duration = Duration::from_secs(60);

/// The ids this hub saw in a file.
#[derive(Default)]
pub struct Seen {
    /// At any time.
    pub ever: BTreeSet<String>,
    /// When it last looked.
    pub last: BTreeSet<String>,
}

/// What a file turns out to be.
pub enum Look {
    Good,
    /// Nothing can be made of it, now or later.
    Damaged(String),
    /// Something this hub does not know how to read.
    Unknown(String),
}

/// How one file is read.
#[derive(Clone, Copy)]
pub struct Reader {
    pub look: fn(&Value) -> Look,
    /// The ids of what it holds.
    pub ids: fn(&Value) -> Vec<String>,
    /// Put in the database what the file has and it lacks, and take out what
    /// an earlier hub forgot. Returns how many entries could not be read.
    pub merge: fn(&Connection, &Value, &Seen) -> Result<usize>,
    /// Take out of the file what the database forgot; whether anything was.
    pub settle: fn(&Connection, &mut Value, &Seen) -> Result<bool>,
}

pub struct Source {
    pub name: String,
    reader: Reader,
    stands: Stands,
}

enum Stands {
    Waiting,
    OutOfReach {
        why: String,
        again: Instant,
    },
    In {
        problem: Option<String>,
        /// It still holds what was forgotten: why, and when to try again.
        unsettled: Option<(String, Instant)>,
    },
}

impl Source {
    pub fn new(name: &str, reader: Reader) -> Self {
        Self {
            name: name.to_owned(),
            reader,
            stands: Stands::Waiting,
        }
    }

    pub(super) fn out_of_reach(&self) -> Option<&str> {
        match &self.stands {
            Stands::OutOfReach { why, .. } => Some(why),
            _ => None,
        }
    }

    pub(super) fn problem(&self) -> Option<&str> {
        match &self.stands {
            Stands::Waiting => None,
            Stands::OutOfReach { why, .. } => Some(why),
            Stands::In { problem, unsettled } => unsettled
                .as_ref()
                .map(|(why, _)| why.as_str())
                .or(problem.as_deref()),
        }
    }

    /// Take the file in, unless that is done.
    pub(super) fn take_in(&mut self, conn: &mut Connection, dir: &Path) {
        match &self.stands {
            Stands::Waiting => {}
            Stands::OutOfReach { again, .. } if *again <= Instant::now() => {}
            Stands::In {
                unsettled: Some((_, again)),
                ..
            } if *again <= Instant::now() => return self.settle(conn, dir),
            _ => return,
        }
        // A write of this hub that was cut off.
        let _ = std::fs::remove_file(unfinished(dir, &self.name));
        match self.merged(conn, dir) {
            Ok(Ok(problem)) => {
                if let Some(why) = &problem {
                    tracing::warn!(%why, "not all earlier notes were taken over");
                }
                self.stands = Stands::In {
                    problem,
                    unsettled: None,
                };
                self.settle(conn, dir);
            }
            Ok(Err(why)) => self.wait(format!("{}: {why}", dir.join(&self.name).display())),
            Err(error) => self.wait(format!("taking over {} failed: {error:#}", self.name)),
        }
    }

    fn wait(&mut self, why: String) {
        tracing::warn!(%why, "earlier notes are out of reach");
        self.stands = Stands::OutOfReach {
            why,
            again: Instant::now() + AGAIN,
        };
    }

    /// The problem to tell, if any. The inner error: the file cannot be read.
    #[allow(clippy::type_complexity)]
    fn merged(
        &self,
        conn: &mut Connection,
        dir: &Path,
    ) -> Result<std::result::Result<Option<String>, String>> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT digest, problem FROM files WHERE name = ?1",
                [&self.name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let path = dir.join(&self.name);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // One that turns up later is another file: what it lacks was
                // not forgotten there.
                if before.is_some() {
                    tx.execute(
                        "UPDATE file_ids SET there = 0 WHERE file = ?1",
                        [&self.name],
                    )?;
                    tx.execute("DELETE FROM files WHERE name = ?1", [&self.name])?;
                    tx.commit()?;
                }
                return Ok(Ok(None));
            }
            Err(error) => return Ok(Err(error.to_string())),
        };
        let digest = digest(&bytes);
        if let Some((known, problem)) = before
            && known == digest
        {
            return Ok(Ok(problem));
        }
        let parsed = serde_json::from_slice::<Value>(&bytes);
        let look = match &parsed {
            Ok(value) => (self.reader.look)(value),
            Err(error) => Look::Damaged(error.to_string()),
        };
        let problem = match (look, parsed) {
            (Look::Unknown(why), _) => return Ok(Err(why)),
            (Look::Good, Ok(value)) => {
                let seen = seen(&tx, &self.name)?;
                let unread = (self.reader.merge)(&tx, &value, &seen)?;
                saw(&tx, &self.name, &(self.reader.ids)(&value))?;
                (unread > 0).then(|| {
                    format!(
                        "{unread} of the notes in {} could not be read; they are still in that file",
                        path.display()
                    )
                })
            }
            (Look::Damaged(why), _) => Some(damaged(&path, &why)),
            (Look::Good, Err(why)) => Some(damaged(&path, &why.to_string())),
        };
        tx.execute(
            "INSERT INTO files (name, digest, problem) VALUES (?1, ?2, ?3)
             ON CONFLICT (name) DO UPDATE SET digest = ?2, problem = ?3",
            params![self.name, digest, problem],
        )?;
        tx.commit()?;
        Ok(Ok(problem))
    }

    /// Take out of the file what was forgotten in the database.
    pub(super) fn settle(&mut self, conn: &mut Connection, dir: &Path) {
        let Stands::In { unsettled, .. } = &mut self.stands else {
            return;
        };
        *unsettled = settled(conn, dir, &self.name, &self.reader)
            .err()
            .map(|error| {
                let why = format!(
                    "what was deleted is still in the backup {}: {error:#}",
                    dir.join(&self.name).display()
                );
                tracing::warn!(%why, "trying again");
                (why, Instant::now() + AGAIN)
            });
    }
}

fn settled(conn: &mut Connection, dir: &Path, name: &str, reader: &Reader) -> Result<()> {
    let path = dir.join(name);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    // A damaged one: see `blank_leftovers`.
    let Ok(mut value) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(());
    };
    if !matches!((reader.look)(&value), Look::Good) {
        return Ok(());
    }
    let seen = seen(conn, name)?;
    if !(reader.settle)(conn, &mut value, &seen)? {
        return Ok(());
    }
    let mut next = serde_json::to_vec(&value)?;
    next.push(b'\n');
    replace(dir, name, &next)?;
    // If this is not reached, the next start finds a file that lacks what the
    // database lacks too. One another hub changed meanwhile keeps its digest.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let ours = tx.execute(
        "UPDATE files SET digest = ?2 WHERE name = ?1 AND digest = ?3",
        params![name, digest(&next), digest(&bytes)],
    )?;
    if ours > 0 {
        saw(&tx, name, &(reader.ids)(&value))?;
    }
    Ok(tx.commit()?)
}

fn seen(conn: &Connection, file: &str) -> Result<Seen> {
    let mut seen = Seen::default();
    let mut ids = conn.prepare_cached("SELECT id, there FROM file_ids WHERE file = ?1")?;
    let mut ids = ids.query([file])?;
    while let Some(row) = ids.next()? {
        let id: String = row.get(0)?;
        if row.get(1)? {
            seen.last.insert(id.clone());
        }
        seen.ever.insert(id);
    }
    Ok(seen)
}

/// The file holds `ids` now.
fn saw(conn: &Connection, file: &str, ids: &[String]) -> Result<()> {
    conn.execute("UPDATE file_ids SET there = 0 WHERE file = ?1", [file])?;
    let mut put = conn.prepare_cached(
        "INSERT INTO file_ids (file, id, there) VALUES (?1, ?2, 1)
         ON CONFLICT (file, id) DO UPDATE SET there = 1",
    )?;
    for id in ids {
        put.execute(params![file, id])?;
    }
    Ok(())
}

fn damaged(path: &Path, why: &str) -> String {
    format!(
        "{} is damaged and its notes could not be taken over; it is left as it is ({why})",
        path.display()
    )
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", sha2::Sha256::digest(bytes))
}

fn unfinished(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.tmp"))
}

/// Replace the file whole. Its temporary file has one name, so that the next
/// start finds what a kill left of it.
fn replace(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let next = unfinished(dir, name);
    let written = (|| {
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let mut file = open.open(&next)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&next, dir.join(name))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&next);
    }
    Ok(written?)
}

/// Take the note `key`, `text` out of what hubs left beside their file `name`:
/// the damaged ones they moved aside, where it is blanked, and temporary files
/// of a write that was cut off, which go.
pub(super) fn blank_leftovers(dir: &Path, name: &str, key: &str, text: &str) -> Result<()> {
    // As serde writes them, the key right before the text in a hub's own files.
    let said = format!("\"text\":{}", Value::from(text));
    let topic = format!("\"key\":{},", Value::from(key));
    let aside = format!("{name}.unreadable-");
    for entry in std::fs::read_dir(dir)?.flatten() {
        let file = entry.file_name();
        let file = file.to_string_lossy();
        let temporary = file.starts_with(".tmp");
        let damaged = file.starts_with(&aside) || file == name;
        if !temporary && !damaged {
            continue;
        }
        let path = entry.path();
        let Ok(mut bytes) = std::fs::read(&path) else {
            continue;
        };
        if temporary {
            let old = entry
                .metadata()
                .and_then(|file| file.modified())
                .ok()
                .and_then(|at| SystemTime::now().duration_since(at).ok())
                .is_some_and(|age| age > ABANDONED);
            if old && found(&bytes, said.as_bytes(), 0).is_some() {
                std::fs::remove_file(&path).with_context(|| path.display().to_string())?;
            }
            continue;
        }
        // The file itself, while it can be read, is rewritten without the note.
        if file == name && serde_json::from_slice::<Value>(&bytes).is_ok() {
            continue;
        }
        let mut blanked = false;
        let mut from = 0;
        while let Some(at) = found(&bytes, said.as_bytes(), from) {
            from = at + said.len();
            // Between the quotes.
            bytes[at + "\"text\":\"".len()..from - 1].fill(b' ');
            if bytes[..at].ends_with(topic.as_bytes()) {
                bytes[at - topic.len() + "\"key\":\"".len()..at - 2].fill(b' ');
            }
            blanked = true;
        }
        if blanked {
            // In place: it takes no space, and a damaged file cannot get worse.
            (|| {
                let mut open = std::fs::OpenOptions::new().write(true).open(&path)?;
                open.seek(SeekFrom::Start(0))?;
                open.write_all(&bytes)?;
                open.sync_all()
            })()
            .with_context(|| path.display().to_string())?;
        }
    }
    Ok(())
}

fn found(bytes: &[u8], what: &[u8], from: usize) -> Option<usize> {
    bytes[from..]
        .windows(what.len())
        .position(|here| here == what)
        .map(|at| from + at)
}
