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
//! - **Made anew**: when a file holds nothing of what was there before, an
//!   earlier hub most likely found it damaged or missing and began another. What
//!   it lacks is kept ([`made_anew`]).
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
    time::Instant,
};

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

#[derive(Default)]
pub struct Merged {
    /// How many entries could not be read.
    pub unread: usize,
    /// Key and text of the notes that have to be gone everywhere now.
    pub gone: Vec<(String, String)>,
}

/// How one file is read.
#[derive(Clone, Copy)]
pub struct Reader {
    pub look: fn(&Value) -> Look,
    /// The ids of what it holds and this hub can read: one it cannot is no
    /// note that was seen, so that it is taken in once it is mended.
    pub ids: fn(&Value) -> Vec<String>,
    /// Put in the database what the file has and it lacks, and take out what
    /// an earlier hub forgot.
    pub merge: fn(&Connection, &Value, &Seen) -> Result<Merged>,
    /// Take out of the file, all of which was taken in, what the database
    /// forgot; whether anything was. `None` where nothing is ever forgotten.
    pub settle: Option<fn(&Connection, &mut Value, &Seen) -> Result<bool>>,
    /// Put in the database (the first) what a backup of it has and it lacks.
    pub restore: fn(&Connection, &Connection, &mut super::backup::Restored) -> Result<()>,
}

pub struct Source {
    pub name: String,
    pub(super) reader: Reader,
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

    /// Take the file in, unless that is done. Whether the database may have
    /// changed.
    pub(super) fn take_in(&mut self, conn: &mut Connection, dir: &Path) -> bool {
        match &self.stands {
            Stands::Waiting => {}
            Stands::OutOfReach { again, .. } if *again <= Instant::now() => {}
            Stands::In {
                unsettled: Some((_, again)),
                ..
            } if *again <= Instant::now() => {
                self.settle(conn, dir);
                return false;
            }
            _ => return false,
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
        true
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
                let mut seen = seen(&tx, &self.name)?;
                let ids = (self.reader.ids)(&value);
                if made_anew(dir, &self.name, &seen.last, &ids) {
                    seen.last.clear();
                }
                let Merged { unread, gone } = (self.reader.merge)(&tx, &value, &seen)?;
                for (key, text) in gone {
                    blank_leftovers(dir, &self.name, &key, &text)?;
                }
                saw(&tx, &self.name, &ids)?;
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
        let done = settled(conn, dir, &self.name, &self.reader);
        if let Ok(false) = done {
            // Changed since it was taken in: that comes first.
            self.stands = Stands::Waiting;
            return;
        }
        *unsettled = done.err().map(|error| {
            let why = format!(
                "what was deleted is still in the backup {}: {error:#}",
                dir.join(&self.name).display()
            );
            tracing::warn!(%why, "trying again");
            (why, Instant::now() + AGAIN)
        });
    }
}

/// Whether the file `name`, which holds `ids` now, is another than the one that
/// held `last`. An earlier hub goes on with the file it finds, so one that
/// shares nothing with it was begun anew, unless all of it was forgotten there.
/// Where both can be, the notes stay: losing them is worse.
fn made_anew(dir: &Path, name: &str, last: &BTreeSet<String>, ids: &[String]) -> bool {
    if last.is_empty() || ids.iter().any(|id| last.contains(id)) {
        return false;
    }
    // Where such a hub moved a damaged one.
    let aside = format!("{name}.unreadable-");
    let moved = std::fs::read_dir(dir).is_ok_and(|mut files| {
        files.any(|file| file.is_ok_and(|f| f.file_name().to_string_lossy().starts_with(&aside)))
    });
    moved || (!ids.is_empty() && last.len() > 1)
}

/// Whether the file says what the database does now; `false` when it is not the
/// one that was taken in.
fn settled(conn: &mut Connection, dir: &Path, name: &str, reader: &Reader) -> Result<bool> {
    let Some(settle) = reader.settle else {
        return Ok(true);
    };
    let path = dir.join(name);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error.into()),
    };
    // A damaged one: see `blank_leftovers`.
    let Ok(mut value) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(true);
    };
    if !matches!((reader.look)(&value), Look::Good) {
        return Ok(true);
    }
    let taken_in = conn
        .prepare_cached("SELECT 1 FROM files WHERE name = ?1 AND digest = ?2")?
        .exists(params![name, digest(&bytes)])?;
    if !taken_in {
        return Ok(false);
    }
    let seen = seen(conn, name)?;
    if !settle(conn, &mut value, &seen)? {
        return Ok(true);
    }
    let mut next = serde_json::to_vec(&value)?;
    next.push(b'\n');
    replace(dir, name, &next)?;
    // If this is not reached, the file is taken in again and lacks what the
    // database lacks too.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let ours = tx.execute(
        "UPDATE files SET digest = ?2 WHERE name = ?1 AND digest = ?3",
        params![name, digest(&next), digest(&bytes)],
    )?;
    if ours > 0 {
        saw(&tx, name, &(reader.ids)(&value))?;
    }
    tx.commit()?;
    Ok(true)
}

pub fn seen(conn: &Connection, file: &str) -> Result<Seen> {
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

/// Remember that the note `id` went, as if in a file `of` its own: a backup may
/// have it.
pub fn gone(conn: &Connection, of: &str, id: &str) -> Result<()> {
    conn.prepare_cached("INSERT OR IGNORE INTO file_ids (file, id, there) VALUES (?1, ?2, 0)")?
        .execute([of, id])?;
    Ok(())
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
    let aside = format!("{name}.unreadable-");
    for entry in std::fs::read_dir(dir)?.flatten() {
        let file = entry.file_name();
        let file = file.to_string_lossy();
        let temporary = file.starts_with(".tmp");
        if !temporary && !file.starts_with(&aside) && file != name {
            continue;
        }
        let path = entry.path();
        let mut bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            // It may hold the note.
            Err(error) if file.starts_with(&aside) => {
                return Err(error).with_context(|| path.display().to_string());
            }
            Err(_) => continue,
        };
        if temporary {
            // This hub has no file that begins so. The desktop app's hub wrote
            // `version` first, the one on its own `notes`.
            let head = &bytes[..bytes.len().min(40)];
            let is_notes = head.windows(9).any(|part| part == b"\"notes\":[");
            if head.starts_with(b"{") && is_notes && blank(&mut bytes, key, text) {
                std::fs::remove_file(&path).with_context(|| path.display().to_string())?;
            }
            continue;
        }
        // The file itself, while it can be read, is rewritten without the note.
        if file == name && serde_json::from_slice::<Value>(&bytes).is_ok() {
            continue;
        }
        if blank(&mut bytes, key, text) {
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

/// Put spaces over the text and the topic of a note in the JSON `bytes`, which
/// may end anywhere; whether it was there.
fn blank(bytes: &mut [u8], key: &str, text: &str) -> bool {
    const KEY: &[u8] = b"\"key\":\"";
    const TEXT: &[u8] = b"\"text\":\"";
    // As serde writes them: a field's name cannot occur within a string.
    let (key, text) = (Value::from(key).to_string(), Value::from(text).to_string());
    let (key, text) = (&key.as_bytes()[1..], &text.as_bytes()[1..]);
    // How much of `value` with its closing quote is at `at`, if it is there.
    let holds = |bytes: &[u8], at: usize, value: &[u8]| {
        let rest = &bytes[at..];
        if rest.starts_with(value) {
            Some(value.len() - 1)
        } else {
            (!rest.is_empty() && value.starts_with(rest)).then_some(rest.len())
        }
    };
    // A power cut can leave zeros where the rest was not written yet.
    let end = (bytes.iter().rposition(|byte| *byte != 0)).map_or(0, |last| last + 1);
    let bytes = &mut bytes[..end];
    let mut blanked = false;
    let mut topic = None;
    let mut at = 0;
    // Every hub writes a note's topic before its text.
    while at < bytes.len() {
        if bytes[at..].starts_with(KEY) {
            at += KEY.len();
            topic = holds(bytes, at, key).map(|length| at..at + length);
        } else if bytes[at..].starts_with(TEXT) {
            at += TEXT.len();
            if at == bytes.len() {
                break;
            }
            let topic = topic.take();
            if let Some(length) = holds(bytes, at, text) {
                bytes[at..at + length].fill(b' ');
                if let Some(topic) = topic {
                    bytes[topic].fill(b' ');
                }
                blanked = true;
            }
        } else {
            at += 1;
        }
    }
    // It ends before that note's text.
    if let Some(topic) = topic {
        bytes[topic].fill(b' ');
        blanked = true;
    }
    blanked
}
