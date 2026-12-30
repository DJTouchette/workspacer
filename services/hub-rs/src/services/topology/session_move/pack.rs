//! The source's side: read the folder, write its objects to one file, and
//! make sure it did not change meanwhile.
use super::{
    DATA_FILE, DataFile, FileKind, Ignored, MANIFEST_VERSION, MAX_BYTES, Manifest, MoveError,
    Names, NotSent, Result, SentFile,
    git::{Git, mode, quoted},
    have::{bounded, commits},
    lfs::lfs,
    scan::{Found, Reading, Repo, Scan, hex, link_text, scan},
};
use crate::services::platform::{blocking, paths};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::{
    collections::{BTreeMap, HashSet},
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// Pack the work in `folder`'s worktree into `out`, a folder of this move's
/// own outside the project. `have`: what [`super::have`] answered on the
/// target. The original is only read. A crash leaves files in `out` alone, so
/// removing that folder removes everything.
pub async fn pack(folder: &Path, have: &[String], out: &Path) -> Result<Manifest> {
    pack_within(folder, have, out, MAX_BYTES, &|| {}).await
}

/// What a folder holds, read before anything is packed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Look {
    /// The top of the folder's worktree.
    pub root: PathBuf,
    pub branch: Option<String>,
    /// How many files differ from the last commit, and their size.
    pub changed_files: u64,
    pub changed_bytes: u64,
    pub stays_behind: NotSent,
}

/// What a move of `folder` would find, or why there can be none. Only reads.
pub async fn look(folder: &Path) -> Result<Look> {
    let repo = Repo::open(folder).await?;
    let scratch = tempfile::tempdir()?;
    let scan = scan(&repo, scratch.path(), Reading::Original).await?;
    let files = sent_files(&scan);
    let bytes = files.iter().map(|file| file.size).sum();
    if bytes > MAX_BYTES {
        let limit = MAX_BYTES;
        return Err(MoveError::TooLarge { bytes, limit });
    }
    let gone = |path: &&String| !scan.working.contains_key(*path);
    Ok(Look {
        root: repo.root.clone(),
        branch: scan.branch.clone(),
        changed_files: (files.len() + scan.committed.keys().filter(gone).count()) as u64,
        changed_bytes: bytes,
        // What of the history is sent is not known before a target says what
        // it has, so the tags and contents of older commits are not in this.
        stays_behind: not_sent(&repo, &scan, &Sending::default()).await?,
    })
}

/// Whether [`pack`] would find a commit to build on in a copy that has the
/// commits `have`. Reads the history only, not the files.
pub async fn builds_on(folder: &Path, have: &[String]) -> Result<()> {
    let repo = Repo::open(folder).await?;
    let head = repo.head().await?.ok_or(MoveError::NoCommit)?;
    missing_commits(&repo, &head, have).await.map(drop)
}

/// [`pack`] with its limit, and `between` run after the objects are written
/// and before the folder is looked at again.
pub(super) async fn pack_within(
    folder: &Path,
    have: &[String],
    out: &Path,
    limit: u64,
    between: &(dyn Fn() + Sync),
) -> Result<Manifest> {
    let repo = Repo::open(folder).await?;
    let out = paths::canonicalize(out)?;
    if paths::contained(&out, &repo.root) {
        return Err(MoveError::Failed(
            "A move cannot be packed into the folder it packs.".into(),
        ));
    }
    private_folder(&out)?;
    // What an earlier call packed must not pass for what this one refuses.
    if let Err(error) = std::fs::remove_file(out.join(DATA_FILE))
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    let first = attempt(&repo, have, &out, limit, between).await;
    match first {
        Err(MoveError::Changed) => attempt(&repo, have, &out, limit, between).await,
        done => done,
    }
}

async fn attempt(
    repo: &Repo,
    have: &[String],
    out: &Path,
    limit: u64,
    between: &(dyn Fn() + Sync),
) -> Result<Manifest> {
    let scratch = tempfile::Builder::new()
        .prefix("scratch-")
        .tempdir_in(out)?;
    let before = scan(repo, scratch.path(), Reading::Original).await?;
    let built = build(repo, &before, have, scratch.path(), limit).await;
    between();
    let again = scratch.path().join("again");
    std::fs::create_dir(&again)?;
    // Also when building failed: a file that went away is the likeliest reason.
    let after = scan(repo, &again, Reading::Original).await?;
    if after.fingerprint(&repo.format) != before.fingerprint(&repo.format) {
        return Err(MoveError::Changed);
    }
    let manifest = built?;
    std::fs::rename(scratch.path().join(DATA_FILE), out.join(DATA_FILE))?;
    Ok(manifest)
}

async fn build(
    repo: &Repo,
    scan: &Scan,
    have: &[String],
    scratch: &Path,
    limit: u64,
) -> Result<Manifest> {
    let files = sent_files(scan);
    let bytes = files.iter().map(|file| file.size).sum();
    if bytes > limit {
        return Err(MoveError::TooLarge { bytes, limit });
    }
    let sending = missing_commits(repo, &scan.head, have).await?;
    let bases = &sending.bases;

    let store = scratch.join("objects");
    // Without the original's objects: git would touch those it has already.
    let writing = repo.git.objects(&store, None)?.config(&["core.fsync=none"]);
    write_contents(repo, &writing, &new_contents(scan), scratch).await?;
    let staged_tree = tree_of(
        &writing,
        &scratch.join("staged"),
        scan.staged
            .iter()
            .map(|(path, item)| (path, item.kind, &item.id)),
    )
    .await?;
    let working_tree = tree_of(
        &writing,
        &scratch.join("working"),
        scan.working
            .iter()
            .map(|(path, found)| (path, found.kind, &found.id)),
    )
    .await?;

    let mut wanted = format!("{}\n{staged_tree}\n{working_tree}\n", scan.head);
    for base in bases {
        // The tree too: without a commit to send, git would not leave out
        // the files of the one before it.
        wanted += &format!("^{base}\n^{base}^{{tree}}\n");
    }
    let made = scratch.join("made");
    std::fs::create_dir(&made)?;
    let packing = repo
        .git
        .objects(&store, Some(&repo.object_store().await?))?;
    let packing = packing.config(&["pack.packSizeLimit=0"]);
    let name = paths::git_argument(&made.join("objects"))?;
    let args = ["pack-objects", "--revs", "--quiet", &name];
    let id = match packing.text(&args, Some(wanted.as_bytes())).await {
        Err(error) if repo.partial().await? => {
            tracing::warn!(%error, "a partial clone could not be packed");
            return Err(MoveError::PartialSource);
        }
        id => id?,
    };
    let file = scratch.join(DATA_FILE);
    std::fs::rename(made.join(format!("objects-{id}.pack")), &file)?;
    let data = blocking(|| describe(&file))?;
    if data.size > limit {
        return Err(MoveError::TooLarge {
            bytes: data.size,
            limit,
        });
    }

    Ok(Manifest {
        version: MANIFEST_VERSION,
        object_format: repo.format.clone(),
        head: scan.head.clone(),
        branch: scan.branch.clone(),
        subfolder: repo.subfolder.clone(),
        bases: bases.clone(),
        commits: sending.commits.len() as u64,
        staged_tree,
        working_tree,
        intent_to_add: scan.intent_to_add.iter().cloned().collect(),
        files,
        deleted: scan
            .committed
            .keys()
            .filter(|path| !scan.working.contains_key(*path))
            .cloned()
            .collect(),
        private: blocking(|| private(repo, scan)),
        digest: scan.fingerprint(&repo.format).digest,
        data,
        not_sent: not_sent(repo, scan, &sending).await?,
    })
}

/// Every file that is not as the commit has it.
fn sent_files(scan: &Scan) -> Vec<SentFile> {
    let differs = |(path, found): &(&String, &Found)| {
        found.kind != FileKind::Submodule
            && scan
                .committed
                .get(*path)
                .is_none_or(|item| item.id != found.id || item.kind != found.kind)
    };
    scan.working
        .iter()
        .filter(differs)
        .map(|(path, found)| SentFile {
            path: path.clone(),
            kind: found.kind,
            size: found.size,
            sha256: found.sha256.clone(),
        })
        .collect()
}

/// Contents on disk that neither the commit nor the index has, by id, with a
/// path that holds each.
fn new_contents(scan: &Scan) -> BTreeMap<&str, (&str, &Found)> {
    let known: HashSet<_> = scan
        .committed
        .values()
        .chain(scan.staged.values())
        .map(|item| item.id.as_str())
        .collect();
    scan.working
        .iter()
        .filter(|(_, found)| !known.contains(found.id.as_str()))
        .map(|(path, found)| (found.id.as_str(), (path.as_str(), found)))
        .collect()
}

/// Write `new` as they are on disk, no filter applied, and check that git
/// read what the scan did.
async fn write_contents(
    repo: &Repo,
    writing: &Git,
    new: &BTreeMap<&str, (&str, &Found)>,
    scratch: &Path,
) -> Result<()> {
    let links = scratch.join("links");
    std::fs::create_dir(&links)?;
    let mut input = Vec::new();
    for (id, (path, found)) in new {
        let on_disk = repo.root.join(path);
        // Git would follow the link and read what it points to.
        if found.kind == FileKind::Link && repo.links {
            let target = std::fs::read_link(&on_disk).map_err(|_| MoveError::Changed)?;
            let copy = links.join(id);
            std::fs::write(&copy, link_text(&target).ok_or(MoveError::Changed)?)?;
            input.extend(quoted(&paths::git_argument(&copy)?));
        } else {
            input.extend(quoted(path));
        }
    }
    let args = ["hash-object", "-w", "--no-filters", "--stdin-paths"];
    let written = writing.text(&args, Some(&input)).await?;
    if !written.lines().eq(new.keys().copied()) {
        return Err(MoveError::Changed);
    }
    Ok(())
}

async fn tree_of<'a>(
    writing: &Git,
    index: &Path,
    files: impl Iterator<Item = (&'a String, FileKind, &'a String)>,
) -> Result<String> {
    let mut input = Vec::new();
    for (path, kind, id) in files {
        input.extend(format!("{} {id}\t{path}\0", mode(kind)).bytes());
    }
    let git = writing.index(index)?;
    let args = ["update-index", "-z", "--index-info"];
    git.bytes(&args, Some(&input)).await?;
    git.text(&["write-tree", "--missing-ok"], None).await
}

/// What of the history is sent.
#[derive(Default)]
pub(super) struct Sending {
    /// The commits to build on.
    pub bases: Vec<String>,
    /// Those after them.
    pub commits: HashSet<String>,
}

async fn missing_commits(repo: &Repo, head: &str, have: &[String]) -> Result<Sending> {
    let known = commits(&repo.git, &repo.format, bounded(have)).await?;
    let mut input = format!("{head}\n");
    for id in &known {
        input += &format!("^{id}\n");
    }
    let args = ["rev-list", "--boundary", "--stdin"];
    let listed = repo.git.text(&args, Some(input.as_bytes())).await?;
    let (bases, new): (Vec<_>, Vec<_>) = listed.lines().partition(|line| line.starts_with('-'));
    if new.is_empty() {
        return Ok(Sending {
            bases: vec![head.to_owned()],
            commits: HashSet::new(),
        });
    }
    let cut = std::fs::read_to_string(repo.common_dir.join("shallow")).unwrap_or_default();
    let cut: HashSet<_> = cut.lines().collect();
    if new.iter().any(|id| cut.contains(id)) {
        return Err(MoveError::ShallowHistory);
    }
    if bases.is_empty() {
        return Err(MoveError::NoSharedHistory);
    }
    Ok(Sending {
        bases: bases.iter().map(|line| line[1..].to_owned()).collect(),
        commits: new.into_iter().map(str::to_owned).collect(),
    })
}

/// The files and folders nobody but their owner can use, the outermost only.
#[cfg(unix)]
fn private(repo: &Repo, scan: &Scan) -> Vec<String> {
    use std::os::unix::fs::MetadataExt;
    let closed = |path: &str| {
        let metadata = std::fs::symlink_metadata(repo.root.join(path));
        metadata.is_ok_and(|m| !m.is_symlink() && m.mode() & 0o077 == 0)
    };
    if closed(".") {
        return vec![".".into()];
    }
    let mut looked = HashSet::new();
    let mut private = Vec::new();
    'files: for path in scan.working.keys() {
        let ends = path.match_indices('/').map(|(at, _)| at);
        for end in ends.chain([path.len()]) {
            let part = &path[..end];
            if looked.insert(part) && closed(part) {
                private.push(part.to_owned());
            }
            if private.last().is_some_and(|last| last == part) {
                continue 'files;
            }
        }
    }
    private
}
#[cfg(not(unix))]
fn private(_: &Repo, _: &Scan) -> Vec<String> {
    Vec::new()
}

async fn not_sent(repo: &Repo, scan: &Scan, sending: &Sending) -> Result<NotSent> {
    let git = &repo.git;
    let stash = ["rev-parse", "--verify", "--quiet", "refs/stash"];
    let stashes = if git.ask(&stash).await?.is_some() {
        let args = ["rev-list", "--walk-reflogs", "--count", "refs/stash"];
        git.text(&args, None).await?.parse().unwrap_or(1)
    } else {
        0
    };
    let args = ["for-each-ref", "--format=%(refname)", "refs/heads"];
    let branches = git.text(&args, None).await?;
    let branches = branches
        .lines()
        .filter_map(|name| name.strip_prefix("refs/heads/"))
        .filter(|name| Some(*name) != scan.branch.as_deref())
        .map(str::to_owned)
        .collect();
    // An annotated tag, and then the commit it is of.
    let format = "--format=%(objectname) %(*objectname) %(refname)";
    let tags = git
        .text(&["for-each-ref", format, "refs/tags"], None)
        .await?;
    let tags = tags.lines().filter_map(|line| {
        let mut parts = line.splitn(3, ' ');
        let of = [parts.next()?, parts.next()?];
        let name = parts.next()?.strip_prefix("refs/tags/")?;
        let sent = of.iter().any(|id| sending.commits.contains(*id));
        sent.then(|| name.to_owned())
    });
    let tags = tags.collect();
    let lfs = lfs(repo, scan, sending).await?;
    let submodules = scan
        .working
        .iter()
        .filter(|(_, found)| found.kind == FileKind::Submodule);
    Ok(NotSent {
        ignored: blocking(|| ignored(&repo.root, &scan.ignored)),
        stashes,
        branches: Names::of(branches),
        tags: Names::of(tags),
        lfs_files: lfs.files,
        lfs_contents: Names::of(lfs.contents),
        lfs_unchecked: lfs.unchecked,
        submodules: Names::of(submodules.map(|(path, _)| path.clone()).collect()),
        submodules_unproven: Names::of(scan.unproven.clone()),
        empty_folders: Names::of(scan.empty_folders.clone()),
        unmarked_files: scan.marked,
        line_endings: scan.line_endings,
    })
}

/// How much the ignored files take, without reading a huge folder to its end.
fn ignored(root: &Path, paths: &[String]) -> Ignored {
    let mut left = 100_000;
    let mut bytes = 0;
    let mut pending: Vec<_> = paths.iter().map(|path| root.join(path)).collect();
    while left > 0
        && let Some(path) = pending.pop()
    {
        left -= 1;
        // `folder/` would follow a link of that name.
        let path: std::path::PathBuf = path.components().collect();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            let inside = std::fs::read_dir(&path).into_iter().flatten().flatten();
            pending.extend(inside.take(left).map(|entry| entry.path()));
        } else {
            bytes += metadata.len();
        }
    }
    Ignored {
        names: Names::of(paths.to_vec()),
        bytes,
        bytes_complete: left > 0,
    }
}

/// The size and digest of the finished data file.
fn describe(path: &Path) -> Result<DataFile> {
    let mut file = std::fs::File::open(path)?;
    let mut sink = std::io::sink();
    let (size, sha256) = copy_hashed(&mut file, &mut sink)?;
    Ok(DataFile {
        name: DATA_FILE.into(),
        size,
        sha256,
    })
}

pub(super) fn copy_hashed(
    from: &mut dyn Read,
    to: &mut dyn Write,
) -> std::io::Result<(u64, String)> {
    let mut hash = sha2::Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    let mut size = 0;
    loop {
        let count = from.read(&mut buffer)?;
        if count == 0 {
            return Ok((size, hex(&hash.finalize())));
        }
        hash.update(&buffer[..count]);
        to.write_all(&buffer[..count])?;
        size += count as u64;
    }
}

fn private_folder(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path).map_err(|error| MoveError::at(path, error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
