//! Changing a file of the work tree without losing what was in it: every
//! discard keeps the file as it was, and `git.undoDiscard` puts it back.
//!
//! What was thrown away is a blob in the repository's own object store, so
//! nothing here can delete it. What to put back where stays in this process:
//! the `undo` a client holds is only a name for it, and cannot be made to
//! write anything else or anywhere else. It ends with the process.
use super::{args, exclusive, operand, repository, run_bytes};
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

/// Folders made for a file. Unless they are to stay, the empty ones go again
/// when dropped.
#[derive(Default)]
struct Folders(Vec<PathBuf>);

impl Folders {
    fn stay(mut self) {
        self.0.clear();
    }
}

impl Drop for Folders {
    fn drop(&mut self) {
        for folder in self.0.iter().rev() {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

/// Make the folders `path` needs in `root`, one by one: never through a link,
/// which could lead out of the repository.
fn folders_for(root: &Path, path: &str) -> Result<Folders> {
    let mut made = Folders::default();
    let mut folder = root.to_owned();
    for part in Path::new(path)
        .parent()
        .into_iter()
        .flat_map(Path::components)
    {
        let std::path::Component::Normal(name) = part else {
            bail!("path is outside the selected repository");
        };
        folder.push(name);
        match std::fs::create_dir(&folder) {
            Ok(()) => made.0.push(folder.clone()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => bail!("{} cannot be made: {e}", folder.display()),
        }
        if !std::fs::symlink_metadata(&folder)?.is_dir() {
            bail!("{} is not a folder any more.", folder.display());
        }
    }
    Ok(made)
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

/// What a discarded file was, its bytes in the repository's object store.
#[derive(Clone)]
pub(super) enum Before {
    Absent,
    /// The blob that holds its bytes.
    File(String, Permissions),
    Link(PathBuf),
}

static DISCARDS: LazyLock<Mutex<VecDeque<Kept>>> = LazyLock::new(Default::default);

/// Whether `path` is a file that is discarded without an undo.
pub(super) fn too_large(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > LARGEST)
}

/// Keep what `file` holds.
pub(super) async fn keep(root: &Path, file: &Path) -> Result<Before> {
    store(root, State::read(file)?).await
}

pub(super) async fn store(root: &Path, state: State) -> Result<Before> {
    Ok(match state {
        State::Absent => Before::Absent,
        State::Link(to) => Before::Link(to),
        State::File { bytes, permissions } => {
            Before::File(hash(root, &["-w", "--stdin"], &bytes).await?, permissions)
        }
    })
}

/// Name `before`, which a discard turns into `after`, for `git.undoDiscard`.
pub(super) fn remember(root: &Path, path: &str, before: Before, after: &State) -> String {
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
    id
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
    let _alone = exclusive(&root).await;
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
    let file = root.join(&target);
    // Its folder may have gone since. That is no change to a file that was
    // gone too, and one to a file that was not.
    let folders = match kept.after {
        Print::Absent => folders_for(&root, &target)?,
        _ => Folders::default(),
    };
    if !file.parent().is_some_and(Path::is_dir) || !replace(&file, &kept.after, &before)? {
        bail!("{target} changed since the discard, so it was left as it is.");
    }
    folders.stay();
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
    fn folders_are_made_in_the_repository_only() {
        let folder = tempfile::tempdir().unwrap();
        let (root, outside) = (folder.path().join("repo"), folder.path().join("outside"));
        std::fs::create_dir_all(root.join("here")).unwrap();
        std::fs::create_dir(&outside).unwrap();
        // Not wanted after all: only what was made goes.
        drop(folders_for(&root, "here/a/b/x.txt").unwrap());
        assert!(root.join("here").is_dir() && !root.join("here/a").exists());
        folders_for(&root, "here/a/b/x.txt").unwrap().stay();
        assert!(root.join("here/a/b").is_dir());
        assert!(folders_for(&root, "../outside/a/x.txt").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
            assert!(folders_for(&root, "link/a/x.txt").is_err());
        }
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        std::fs::write(root.join("file"), "x").unwrap();
        assert!(folders_for(&root, "file/x.txt").is_err());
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
