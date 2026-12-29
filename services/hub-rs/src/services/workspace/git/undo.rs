//! Changing a file of the work tree without losing what was in it: every
//! discard keeps the file as it was, and `git.undoDiscard` puts it back.
//!
//! What was thrown away is a blob in the repository's own object store, so
//! nothing here can delete it. What to put back where stays in this process:
//! the `undo` a client holds is only a name for it, and cannot be made to
//! write anything else or anywhere else. It ends with the process.
use super::{args, operand, repository, run_bytes};
use crate::runtime::params::lenient;
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs::Permissions,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};
use workspacer_kernel::ProjectPath;

/// The largest file changed in part, or kept for an undo.
pub(super) const LARGEST: u64 = 64 * 1024 * 1024;
/// The discards that can still be undone, newest last.
const KEPT: usize = 200;

/// What a path holds.
#[derive(Clone)]
pub(super) enum State {
    Absent,
    File {
        bytes: Vec<u8>,
        permissions: Permissions,
    },
    /// A link itself, never what it points to.
    Link(PathBuf),
}

impl State {
    pub(super) fn read(path: &Path) -> Result<Self> {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::Absent),
            Err(e) => return Err(e.into()),
        };
        if meta.file_type().is_symlink() {
            return Ok(Self::Link(std::fs::read_link(path)?));
        }
        if !meta.is_file() {
            bail!("{} is not a file", path.display());
        }
        if meta.len() > LARGEST {
            bail!(
                "The file is larger than {} MB, which is too large for this.",
                LARGEST / (1024 * 1024)
            );
        }
        Ok(Self::File {
            bytes: std::fs::read(path)?,
            permissions: meta.permissions(),
        })
    }

    pub(super) fn print(&self) -> Print {
        match self {
            Self::Absent => Print::Absent,
            Self::File { bytes, permissions } => {
                Print::File(Sha256::digest(bytes).into(), permissions.clone())
            }
            Self::Link(to) => Print::Link(to.clone()),
        }
    }

    fn write(&self, path: &Path) -> Result<()> {
        match self {
            Self::Absent => {}
            Self::File { bytes, permissions } => {
                std::fs::write(path, bytes)?;
                std::fs::set_permissions(path, permissions.clone())?;
            }
            #[cfg(unix)]
            Self::Link(to) => std::os::unix::fs::symlink(to, path)?,
            #[cfg(not(unix))]
            Self::Link(_) => bail!("a link cannot be put back on this system"),
        }
        Ok(())
    }
}

/// Enough of a [`State`] to know it again.
#[derive(Clone, PartialEq)]
pub(super) enum Print {
    Absent,
    File([u8; 32], Permissions),
    Link(PathBuf),
}

/// A file moved out of its place, into a folder beside it. Unless released it
/// goes back when dropped, so no error and no call given up can lose it.
pub(super) struct Aside {
    folder: Option<tempfile::TempDir>,
    home: PathBuf,
    held: PathBuf,
}

impl Aside {
    /// None when there is no such file.
    pub(super) fn take(file: &Path) -> Result<Option<Self>> {
        if std::fs::symlink_metadata(file)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        {
            return Ok(None);
        }
        let folder = beside(file)?;
        let held = folder.path().join("held");
        match std::fs::rename(file, &held) {
            Ok(()) => Ok(Some(Self {
                folder: Some(folder),
                home: file.to_owned(),
                held,
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.held
    }

    /// The file was kept or replaced: let it go.
    pub(super) fn release(mut self) {
        self.folder.take();
    }

    pub(super) fn put_back(mut self) -> Result<()> {
        self.settle()
    }

    fn settle(&mut self) -> Result<()> {
        let Some(folder) = self.folder.take() else {
            return Ok(());
        };
        if let Err(error) = place(&self.held, &self.home) {
            // Something else has its name now. Neither is to be lost.
            let kept = folder.keep().join("held");
            bail!(
                "{} could not be put back ({error}). What it held is in {}.",
                self.home.display(),
                kept.display()
            );
        }
        Ok(())
    }
}

impl Drop for Aside {
    fn drop(&mut self) {
        if let Err(error) = self.settle() {
            tracing::error!("{error}");
        }
    }
}

/// An empty folder on the same file system as `file`, to rename from and to.
fn beside(file: &Path) -> Result<tempfile::TempDir> {
    let parent = file.parent().ok_or_else(|| anyhow!("not a file"))?;
    tempfile::Builder::new()
        .prefix(".workspacer-discard-")
        .tempdir_in(parent)
        .map_err(|error| anyhow!("{} cannot be written: {error}", parent.display()))
}

/// Move `from` to `to`, never over something that is there.
fn place(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::hard_link(from, to) {
        Ok(()) => return std::fs::remove_file(from),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(e),
        // A file system without hard links, or something that takes none.
        Err(_) => {}
    }
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    std::fs::rename(from, to)
}

/// Make `file` hold `new`, if it is still as `expected`. False, and nothing
/// touched, when it is not. The file is looked at after it was moved away, so
/// a program that wrote to it a moment ago is noticed too.
pub(super) fn replace(file: &Path, expected: &Print, new: &State) -> Result<bool> {
    let folder = beside(file)?;
    let made = folder.path().join("made");
    new.write(&made)?;
    let aside = Aside::take(file)?;
    let found = match &aside {
        Some(aside) => State::read(aside.path()).map(|state| state.print()),
        None => Ok(Print::Absent),
    };
    if !found.is_ok_and(|found| found == *expected) {
        if let Some(aside) = aside {
            aside.put_back()?;
        }
        return Ok(false);
    }
    if !matches!(new, State::Absent)
        && let Err(error) = place(&made, file)
    {
        // Taken in the meantime, by someone who replaced the file: theirs now.
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            if let Some(aside) = aside {
                aside.release();
            }
            return Ok(false);
        }
        return Err(error.into());
    }
    if let Some(aside) = aside {
        aside.release();
    }
    Ok(true)
}

/// How to put back what a discard threw away.
#[derive(Clone)]
struct Kept {
    id: String,
    root: PathBuf,
    path: String,
    before: Before,
    after: Print,
}

#[derive(Clone)]
enum Before {
    Absent,
    /// The blob that holds its bytes.
    File(String, Permissions),
    Link(PathBuf),
}

static DISCARDS: LazyLock<Mutex<VecDeque<Kept>>> = LazyLock::new(Default::default);

/// Keep `before`, which a discard turns into `after`, and name it.
pub(super) async fn remember(
    root: &Path,
    path: &str,
    before: State,
    after: &State,
) -> Result<String> {
    let before = match before {
        State::Absent => Before::Absent,
        State::Link(to) => Before::Link(to),
        State::File { bytes, permissions } => {
            Before::File(hash(root, &["-w", "--stdin"], &bytes).await?, permissions)
        }
    };
    let id = uuid::Uuid::new_v4().simple().to_string();
    let mut discards = DISCARDS.lock().unwrap();
    if discards.len() >= KEPT {
        discards.pop_front();
    }
    discards.push_back(Kept {
        id: id.clone(),
        root: root.to_owned(),
        path: path.to_owned(),
        before,
        after: after.print(),
    });
    Ok(id)
}

/// `git hash-object` with `options`, of `bytes`.
pub(super) async fn hash(root: &Path, options: &[&str], bytes: &[u8]) -> Result<String> {
    let mut argv = args(&["hash-object"]);
    argv.extend(args(options));
    let answer = run_bytes(root, &argv, bytes).await?;
    Ok(String::from_utf8(answer)?.trim().to_owned())
}

pub(super) async fn blob(root: &Path, id: &str) -> Result<Vec<u8>> {
    run_bytes(root, &args(&["cat-file", "blob", id]), b"").await
}

/// `git.undoDiscard { cwd, path, undo }`.
#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct UndoDiscard {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    path: Option<String>,
    #[serde(deserialize_with = "lenient")]
    undo: Option<String>,
}

/// `git.undoDiscard`: put a file back as it was before a discard, once, and
/// only if nothing has touched it since.
pub(super) async fn undo_discard(params: UndoDiscard) -> Result<Value> {
    let (_, root) = repository(&params.cwd).await?;
    let path = params.path.as_deref().unwrap_or("");
    if path.is_empty() {
        bail!("undo requires a file path");
    }
    let target = operand(&root, path)?;
    let id = params.undo.as_deref().unwrap_or("");
    let kept = DISCARDS
        .lock()
        .unwrap()
        .iter()
        .find(|kept| kept.id == id && kept.root == root && kept.path == target)
        .cloned();
    let Some(kept) = kept else {
        bail!(
            "This discard can no longer be undone here: it was undone already, or Workspacer restarted since."
        );
    };
    let before = match kept.before {
        Before::Absent => State::Absent,
        Before::Link(to) => State::Link(to),
        Before::File(id, permissions) => State::File {
            bytes: blob(&root, &id).await?,
            permissions,
        },
    };
    if !replace(&root.join(&target), &kept.after, &before)? {
        bail!("{target} changed since the discard, so it was left as it is.");
    }
    DISCARDS.lock().unwrap().retain(|kept| kept.id != id);
    Ok(json!({"ok":true}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(state: &State) -> &[u8] {
        match state {
            State::File { bytes, .. } => bytes,
            _ => panic!("not a file"),
        }
    }

    #[test]
    fn a_file_written_in_the_meantime_is_left_alone() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("a.txt");
        std::fs::write(&file, "seen").unwrap();
        let seen = State::read(&file).unwrap();
        let State::File { permissions, .. } = seen.clone() else {
            unreachable!()
        };
        let new = State::File {
            bytes: b"new".to_vec(),
            permissions,
        };
        std::fs::write(&file, "theirs").unwrap();
        assert!(!replace(&file, &seen.print(), &new).unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), b"theirs");
        assert!(!replace(&file, &Print::Absent, &new).unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), b"theirs");

        let theirs = State::read(&file).unwrap().print();
        assert!(replace(&file, &theirs, &new).unwrap());
        assert_eq!(text(&State::read(&file).unwrap()), b"new");
        // Nothing of the way there is left beside it.
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_file_taken_aside_goes_back_unless_its_name_is_taken() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("a.txt");
        std::fs::write(&file, "mine").unwrap();
        drop(Aside::take(&file).unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), b"mine");

        let aside = Aside::take(&file).unwrap().unwrap();
        std::fs::write(&file, "theirs").unwrap();
        let error = aside.put_back().unwrap_err().to_string();
        assert_eq!(std::fs::read(&file).unwrap(), b"theirs");
        let kept = error.split(" is in ").nth(1).unwrap().trim_end_matches('.');
        assert_eq!(std::fs::read(kept).unwrap(), b"mine");
        assert!(Aside::take(&folder.path().join("none")).unwrap().is_none());
    }
}
