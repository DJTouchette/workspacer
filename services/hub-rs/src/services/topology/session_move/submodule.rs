//! Whether a submodule holds work: of a submodule only the commit id is sent.
use super::{
    FileKind, MoveError, Result,
    git::quoted,
    lfs,
    scan::{Found, Reading, Repo, Scan, named, scan},
};
use crate::services::platform::paths;
use std::path::Path;

/// Refuse the submodule at `path` if it, or one inside it, holds anything that
/// its recorded commit does not say, or a commit that neither a remote nor a
/// tag has. Answers those that only a tag has, which may not have come from a
/// remote. It is read like the project itself, for git's own answer leaves out
/// what it was told to overlook.
pub(super) async fn check(
    repo: &Repo,
    path: &str,
    id: &str,
    scratch: &Path,
) -> Result<Vec<String>> {
    let folder = repo.root.join(path);
    let changed = || Err(MoveError::SubmoduleChanged(vec![path.to_owned()]));
    if std::fs::symlink_metadata(folder.join(".git")).is_err() {
        // Not checked out, so there must be nothing in it.
        let mut inside = std::fs::read_dir(&folder).map_err(|e| MoveError::reading(path, e))?;
        return if inside.next().is_some() {
            changed()
        } else {
            Ok(Vec::new())
        };
    }
    let inner = Repo::open(&folder).await?;
    if inner.root != paths::canonicalize(&folder)? || inner.head().await?.as_deref() != Some(id) {
        return changed();
    }
    // Where a shallow history ends, it was fetched to.
    let shallow = std::fs::read_to_string(inner.common_dir.join("shallow")).unwrap_or_default();
    let fetched = shallow.lines().any(|end| end == id);
    let mut unproven = Vec::new();
    if !fetched && !has(&inner, "refs/remotes", id).await? {
        if !has(&inner, "refs/tags", id).await? {
            return changed();
        }
        unproven.push(path.to_owned());
    }
    let scratch = tempfile::tempdir_in(scratch)?;
    let below = |name: String| format!("{path}/{name}");
    match Box::pin(scan(&inner, scratch.path(), Reading::Submodule)).await {
        Ok(scan) if is_clean(&inner, &scan).await? => {
            unproven.extend(scan.unproven.into_iter().map(below));
            Ok(unproven)
        }
        Ok(_) => changed(),
        Err(MoveError::SubmoduleChanged(inside)) => Err(MoveError::SubmoduleChanged(
            inside.into_iter().map(below).collect(),
        )),
        Err(MoveError::Unreadable { path, why }) => Err(MoveError::Unreadable {
            path: below(path),
            why,
        }),
        Err(MoveError::BadPath { path, why }) => Err(MoveError::BadPath {
            path: below(path),
            why,
        }),
        Err(error @ (MoveError::Failed(_) | MoveError::Changed)) => Err(error),
        Err(_) => changed(),
    }
}

/// Whether a ref of this kind leads to the commit.
async fn has(repo: &Repo, refs: &str, id: &str) -> Result<bool> {
    let contains = format!("--contains={id}");
    let args = ["for-each-ref", "--count=1", &contains, refs];
    Ok(!repo.git.text(&args, None).await?.is_empty())
}

async fn is_clean(repo: &Repo, scan: &Scan) -> Result<bool> {
    if scan.staged != scan.committed
        || !scan.intent_to_add.is_empty()
        || !scan.working.keys().eq(scan.staged.keys())
    {
        return Ok(false);
    }
    let differs = |(path, found): &(&String, &Found)| {
        let item = &scan.staged[*path];
        item.id != found.id || item.kind != found.kind
    };
    let different: Vec<_> = scan.working.iter().filter(differs).collect();
    if different.is_empty() {
        return Ok(true);
    }
    let plain = |kind| matches!(kind, FileKind::File | FileKind::Executable);
    if different
        .iter()
        .any(|(path, found)| scan.staged[*path].kind != found.kind || !plain(found.kind))
    {
        return Ok(false);
    }

    // Files are not on disk as they are stored where line endings or a filter
    // change them.
    let input: Vec<u8> = different
        .iter()
        .flat_map(|(path, _)| quoted(path))
        .collect();
    let git = scan.git.config(&["core.safecrlf=false"]);
    let args = ["hash-object", "--stdin-paths"];
    let stored = git.text(&args, Some(&input)).await?;
    let mut left = Vec::new();
    for ((path, found), stored) in different.into_iter().zip(stored.lines()) {
        let id = &scan.staged[path].id;
        let pointer = lfs::pointer(found);
        let size = pointer.len() as u64;
        if stored != id && named(repo, found.kind, size, &mut pointer.as_bytes(), path)?.id != *id {
            left.push(path);
        }
    }
    if left.is_empty() {
        return Ok(true);
    }
    // Any other filter is a program that is not run here. What is left is
    // git's note of the file's size and times, unless git was told not to look.
    let filters = lfs::filters(&scan.git, left.iter().copied()).await?;
    if scan.marked > 0 || left.iter().any(|path| !filters.contains_key(*path)) {
        return Ok(false);
    }
    let args = ["diff-files", "--name-only", "-z"];
    let touched = scan.git.names(&args, None).await?;
    Ok(!left.iter().any(|path| touched.contains(path)))
}
