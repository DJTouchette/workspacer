//! Reads the whole state of a worktree: the commit, what is staged, and every
//! file's bytes. The same reading describes the original and proves the copy.
use super::{
    FileKind, MoveError, Result,
    git::{Git, Item, Tree, batches, quoted},
    names, submodule,
};
use crate::services::{
    platform::{blocking, paths},
    workspace::worktrees::review_worktree,
};
use sha1::Digest;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::Metadata,
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

/// A worktree and how git reads its files.
pub(super) struct Repo {
    pub root: PathBuf,
    /// This worktree's own Git directory.
    pub git_dir: PathBuf,
    /// The one every worktree of the repository shares.
    pub common_dir: PathBuf,
    pub format: String,
    /// The opened folder, from `root`.
    pub subfolder: String,
    pub git: Git,
    /// Whether the executable bit on disk means anything here.
    pub file_modes: bool,
    /// Whether links are links here, and not small files.
    pub links: bool,
    autocrlf: bool,
}

/// One file as it is on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Found {
    pub kind: FileKind,
    /// The id git gives these very bytes.
    pub id: String,
    pub size: u64,
    pub sha256: String,
}

pub(super) enum Reading<'a> {
    /// The folder to pack.
    Original,
    /// A worktree that [`super::unpack`] filled. Only the bytes count, not
    /// what this machine's settings make of them, and these paths count even
    /// where git ignores them.
    Arrived(&'a BTreeSet<String>),
    /// A submodule of the original, of which nothing is sent.
    Submodule,
}

pub(super) struct Scan {
    /// Git with the copy of the index, for as long as the scratch folder is
    /// there. A command that reads the original's own may touch it.
    pub git: Git,
    pub branch: Option<String>,
    pub head: String,
    pub committed: Tree,
    pub staged: Tree,
    pub intent_to_add: BTreeSet<String>,
    pub working: BTreeMap<String, Found>,
    /// Ignored paths; a folder ends in `/`.
    pub ignored: Vec<String>,
    pub empty_folders: Vec<String>,
    /// Entries with an assume-unchanged or skip-worktree mark.
    pub marked: u64,
    /// See [`super::NotSent::submodules_unproven`].
    pub unproven: Vec<String>,
    /// See [`super::NotSent::line_endings`].
    pub line_endings: u64,
}

/// What a folder holds, for telling whether it changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    pub branch: Option<String>,
    pub head: String,
    /// Over the commit, the staged state and every file's bytes.
    pub digest: String,
}

/// Reads every file of `folder`'s worktree that git does not ignore, so that
/// no time stamp has to be trusted. Compare with an earlier answer, or with
/// the digest of a manifest.
pub async fn fingerprint(folder: &Path) -> Result<Fingerprint> {
    let repo = Repo::open(folder).await?;
    let scratch = tempfile::tempdir()?;
    Ok(scan(&repo, scratch.path(), Reading::Original)
        .await?
        .fingerprint(&repo.format))
}

/// One text for everything a person could have done in `folder` since: its
/// [`fingerprint`], and the names, sizes and times of the ignored files.
pub async fn traces(folder: &Path) -> Result<String> {
    let repo = Repo::open(folder).await?;
    let scratch = tempfile::tempdir()?;
    let scan = scan(&repo, scratch.path(), Reading::Original).await?;
    let mut text = format!("{:?}\n", scan.fingerprint(&repo.format));
    for path in &scan.ignored {
        let found = std::fs::symlink_metadata(repo.root.join(path.trim_end_matches('/')))?;
        // The time of a folder says too little to be worth a wrong answer.
        let at = if found.is_dir() {
            None
        } else {
            Some((found.len(), found.modified().ok()))
        };
        text += &format!("{path:?} {at:?}\n");
    }
    Ok(hex(&sha2::Sha256::digest(text)))
}

impl Repo {
    pub async fn open(folder: &Path) -> Result<Self> {
        let folder = paths::canonicalize(folder)?;
        if !folder.is_dir() {
            return Err(MoveError::NotARepository);
        }
        let git = Git::plain(&folder);
        let args = [
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--absolute-git-dir",
            "--git-common-dir",
            "--show-object-format",
            "--show-prefix",
        ];
        let answer = git.run(&args, None).await?;
        if !answer.status.success() {
            let why = String::from_utf8_lossy(&answer.stderr);
            if why.contains("not a git repository") || why.contains("must be run in a work tree") {
                return Err(MoveError::NotARepository);
            }
            return Err(MoveError::Failed(format!("git: {}", why.trim())));
        }
        let answer = String::from_utf8_lossy(&answer.stdout).into_owned();
        let lines: Vec<_> = answer.lines().collect();
        let [root, git_dir, common_dir, format, ref prefix @ ..] = lines[..] else {
            return Err(MoveError::Failed(
                "git rev-parse answered too little".into(),
            ));
        };
        let root = paths::canonicalize(Path::new(root))?;
        let git = Git::guarded(&root).await?;
        // The setting may be wrong for this disk, and git then hides files.
        let folds = format!("core.ignoreCase={}", folds_case(&root)?);
        let git = git.config(&[&folds]);
        let autocrlf = git.ask(&["config", "--get", "core.autocrlf"]).await?;
        let off = ["", "false", "no", "off", "0"];
        Ok(Self {
            git_dir: paths::canonicalize(Path::new(git_dir))?,
            common_dir: paths::canonicalize(Path::new(common_dir))?,
            format: format.to_owned(),
            subfolder: prefix.concat().trim_end_matches('/').to_owned(),
            file_modes: git.flag("core.fileMode", cfg!(unix)).await?,
            links: git.flag("core.symlinks", cfg!(unix)).await?,
            autocrlf: autocrlf.is_some_and(|v| !off.contains(&v.to_lowercase().as_str())),
            root,
            git,
        })
    }

    pub async fn head(&self) -> Result<Option<String>> {
        let args = ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"];
        self.git.ask(&args).await
    }

    async fn branch(&self) -> Result<Option<String>> {
        let head = self.git.ask(&["symbolic-ref", "--quiet", "HEAD"]).await?;
        Ok(head.map(|name| {
            name.strip_prefix("refs/heads/")
                .map_or(name.clone(), str::to_owned)
        }))
    }

    /// Whether this copy may leave out objects its history has.
    pub async fn partial(&self) -> Result<bool> {
        let key = r"^(extensions\.partialclone|remote\..*\.promisor)$";
        let set = self.git.ask(&["config", "--get-regexp", key]).await?;
        Ok(set.is_some())
    }

    pub async fn object_store(&self) -> Result<PathBuf> {
        let args = [
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ];
        Ok(PathBuf::from(self.git.text(&args, None).await?))
    }
}

/// Whether the disk takes two cases of a name for one, asked without writing:
/// whether `.git` also answers to a name that is not listed.
fn folds_case(root: &Path) -> Result<bool> {
    if std::fs::symlink_metadata(root.join(".GIT")).is_err() {
        return Ok(false);
    }
    for entry in std::fs::read_dir(root)? {
        if entry?.file_name() == ".GIT" {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The git operation this worktree is in the middle of.
fn in_progress(git_dir: &Path) -> Option<&'static str> {
    [
        ("rebase-apply/applying", "git am"),
        ("rebase-apply", "rebase"),
        ("rebase-merge", "rebase"),
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("sequencer", "cherry-pick or revert"),
        ("BISECT_LOG", "bisect"),
    ]
    .into_iter()
    .find(|(file, _)| std::fs::symlink_metadata(git_dir.join(file)).is_ok())
    .map(|(_, what)| what)
}

/// One line of `git ls-files --stage -v`.
struct Entry {
    path: String,
    item: Item,
    skip_worktree: bool,
    assume_unchanged: bool,
}

/// Copy the index into `scratch`, whole: git updates the time of the shared
/// part of a split index whenever it reads one.
async fn copy_index(repo: &Repo, scratch: &Path) -> Result<PathBuf> {
    let index = scratch.join("index");
    let original = repo.git_dir.join("index");
    let modified = match std::fs::metadata(&original) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(index),
        metadata => metadata?.modified()?,
    };
    std::fs::copy(&original, &index)?;
    // Git compares it with the times of files.
    std::fs::File::options()
        .write(true)
        .open(&index)?
        .set_modified(modified)?;

    let mut shared = Vec::new();
    for entry in std::fs::read_dir(&repo.git_dir)? {
        let name = entry?.file_name();
        if name.to_string_lossy().starts_with("sharedindex.") {
            shared.push(name);
        }
    }
    if !shared.is_empty() {
        // Git looks for the shared part in its own directory only.
        let stand_in = scratch.join("git-dir");
        std::fs::create_dir(&stand_in)?;
        for name in shared {
            std::fs::copy(repo.git_dir.join(&name), stand_in.join(&name))?;
        }
        std::fs::copy(repo.git_dir.join("HEAD"), stand_in.join("HEAD"))?;
        let git = repo.git.index(&index)?;
        let git = git.stand_in(&stand_in, &repo.common_dir, &repo.root)?;
        git.text(&["update-index", "--no-split-index"], None)
            .await?;
    }
    Ok(index)
}

/// Read `repo`'s worktree. `scratch` gets a copy of the index and the objects
/// that naming its tree takes: git may write to those, never to the originals.
pub(super) async fn scan(repo: &Repo, scratch: &Path, reading: Reading<'_>) -> Result<Scan> {
    if review_worktree(&repo.root) {
        return Err(MoveError::UnderReview);
    }
    if let Some(what) = in_progress(&repo.git_dir) {
        return Err(MoveError::InProgress(what.into()));
    }
    let head = repo.head().await?.ok_or(MoveError::NoCommit)?;
    let branch = repo.branch().await?;

    let store = scratch.join("objects");
    std::fs::create_dir_all(&store)?;
    let git = repo.git.index(&copy_index(repo, scratch).await?)?;
    let entries = entries(&git).await?;
    let committed = repo.git.tree(&head).await?;
    // Without the objects there are: git would touch those it has already.
    let naming = git.objects(&store, None)?;
    // The index may remember its trees, and some versions of git (2.51 for
    // one) then answer without writing them, though `store` lacks them.
    let write = ["write-tree", "--missing-ok", "--ignore-cache-tree"];
    let staged_tree = naming.text(&write, None).await?;
    let staged = naming.tree(&staged_tree).await?;
    // The one kind of entry a tree leaves out.
    let intent_to_add: BTreeSet<_> = entries
        .iter()
        .filter(|entry| !staged.contains_key(&entry.path))
        .map(|entry| entry.path.clone())
        .collect();

    let listing = ["ls-files", "--others", "--exclude-standard", "-z"];
    let mut untracked = git.names(&listing, None).await?;
    let mut spelled = Spelling::new(|folder: &str| {
        let entries = std::fs::read_dir(repo.root.join(folder));
        let entries = entries.into_iter().flatten().flatten();
        entries
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect()
    });
    if let Reading::Arrived(expected) = reading {
        let listed: HashSet<_> = untracked.iter().cloned().collect();
        let tracked: HashSet<_> = entries.iter().map(|entry| &entry.path).collect();
        untracked.extend(
            expected
                .iter()
                .filter(|path| !listed.contains(*path) && !tracked.contains(path))
                .filter(|path| spelled.is(path))
                .cloned(),
        );
    }
    let (nested, untracked): (Vec<_>, Vec<_>) =
        untracked.into_iter().partition(|path| path.ends_with('/'));
    if !nested.is_empty() {
        return Err(MoveError::NestedRepositories(nested));
    }
    let listing = [
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
        "-z",
    ];
    let ignored = git.names(&listing, None).await?;
    if !matches!(reading, Reading::Submodule) {
        for path in entries.iter().map(|e| &e.path).chain(&untracked) {
            names::check(path, false)?;
        }
    }

    let empty_folders = {
        let known = entries.iter().map(|e| e.path.as_str());
        let known = known.chain(untracked.iter().map(String::as_str));
        let submodules = entries
            .iter()
            .filter(|e| e.item.kind == FileKind::Submodule)
            .map(|e| e.path.as_str());
        let walk = Walk {
            root: &repo.root,
            known: known.chain(ignored.iter().map(String::as_str)).collect(),
            skipped: submodules
                .chain(ignored.iter().filter_map(|path| path.strip_suffix('/')))
                .collect(),
        };
        let walked = blocking(|| walk.run(|path| identity(repo, path)))?;
        refuse_special(&git, walked.special).await?;
        if !walked.unknown.is_empty() {
            return Err(MoveError::Overlooked(walked.unknown));
        }
        walked.empty
    };

    let mut working = BTreeMap::new();
    let mut unproven = Vec::new();
    let mut wanted = Vec::new();
    for entry in &entries {
        if entry.item.kind == FileKind::Submodule
            && std::fs::symlink_metadata(repo.root.join(&entry.path)).is_ok_and(|m| m.is_dir())
        {
            let checked = submodule::check(repo, &entry.path, &entry.item.id, scratch);
            unproven.extend(checked.await?);
            let found = Found {
                kind: FileKind::Submodule,
                id: entry.item.id.clone(),
                size: 0,
                sha256: String::new(),
            };
            working.insert(entry.path.clone(), found);
        } else if !matches!(reading, Reading::Arrived(_)) || spelled.is(&entry.path) {
            wanted.push((entry.path.as_str(), Some(entry.item.kind)));
        }
    }
    wanted.extend(untracked.iter().map(|path| (path.as_str(), None)));
    working.extend(blocking(|| read_all(repo, &wanted))?);

    refuse_hidden(&entries, &working)?;
    let gone: Vec<_> = intent_to_add
        .iter()
        .filter(|path| !working.contains_key(*path))
        .cloned()
        .collect();
    if !gone.is_empty() {
        return Err(MoveError::IntentWithoutFile(gone));
    }
    let mut line_endings = 0;
    if repo.autocrlf && matches!(reading, Reading::Original) {
        let converted = converted_by_settings(repo, &staged, &working).await?;
        line_endings = converted.len() as u64;
        let wanted = converted.into_iter().map(|path| {
            let id = staged[&path].id.clone();
            let size = working[&path].size;
            (path, id, size)
        });
        for batch in batches(wanted.collect(), |(_, _, size)| *size) {
            let ids: Vec<_> = batch.iter().map(|(_, id, _)| id.as_str()).collect();
            let contents = repo.git.contents(&ids).await?;
            for ((path, _, _), content) in batch.iter().zip(contents) {
                let kind = working[path].kind;
                let size = content.len() as u64;
                let found = named(repo, kind, size, &mut &content[..], path)?;
                working.insert(path.clone(), found);
            }
        }
    }
    Ok(Scan {
        git,
        branch,
        head,
        committed,
        staged,
        intent_to_add,
        working,
        ignored,
        empty_folders,
        unproven,
        marked: entries
            .iter()
            .filter(|e| e.skip_worktree || e.assume_unchanged)
            .count() as u64,
        line_endings,
    })
}

impl Scan {
    pub fn fingerprint(&self, format: &str) -> Fingerprint {
        Fingerprint {
            branch: self.branch.clone(),
            head: self.head.clone(),
            digest: self.digest(format),
        }
    }

    fn digest(&self, format: &str) -> String {
        let mut hash = sha2::Sha256::new();
        let mut field = |bytes: &[u8]| {
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
        };
        field(b"workspacer session move 1");
        field(format.as_bytes());
        field(self.head.as_bytes());
        field(&self.staged.len().to_be_bytes());
        for (path, item) in &self.staged {
            field(path.as_bytes());
            field(super::git::mode(item.kind).as_bytes());
            field(item.id.as_bytes());
        }
        field(&self.intent_to_add.len().to_be_bytes());
        for path in &self.intent_to_add {
            field(path.as_bytes());
        }
        field(&self.working.len().to_be_bytes());
        for (path, found) in &self.working {
            field(path.as_bytes());
            field(super::git::mode(found.kind).as_bytes());
            field(found.id.as_bytes());
            field(found.sha256.as_bytes());
        }
        hex(&hash.finalize())
    }
}

async fn entries(git: &Git) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    let mut conflicts = BTreeSet::new();
    let listing = ["ls-files", "--cached", "--stage", "-v", "-z"];
    for line in git.names(&listing, None).await? {
        // `<tag> <mode> <id> <stage>\t<path>`; a small letter for a tag means
        // assume-unchanged.
        let entry = line.split_once('\t').and_then(|(about, path)| {
            let about: Vec<_> = about.split(' ').collect();
            let [tag, mode, id, stage] = about[..] else {
                return None;
            };
            if stage != "0" {
                conflicts.insert(path.to_owned());
            }
            Some(Entry {
                path: path.to_owned(),
                item: Item {
                    kind: super::git::kind(mode)?,
                    id: id.to_owned(),
                },
                skip_worktree: tag.eq_ignore_ascii_case("s"),
                assume_unchanged: tag.bytes().all(|b| b.is_ascii_lowercase()),
            })
        });
        entries.push(
            entry.ok_or_else(|| MoveError::Failed(format!("git ls-files answered {line:?}")))?,
        );
    }
    if !conflicts.is_empty() {
        return Err(MoveError::Conflicts(conflicts.into_iter().collect()));
    }
    Ok(entries)
}

/// Refuse what git was told not to look at, unless it is as the index says.
fn refuse_hidden(entries: &[Entry], working: &BTreeMap<String, Found>) -> Result<()> {
    let mut hidden = Vec::new();
    for entry in entries {
        if !entry.skip_worktree && !entry.assume_unchanged {
            continue;
        }
        match working.get(&entry.path) {
            None if entry.skip_worktree => return Err(MoveError::SparseCheckout),
            Some(found) if found.id == entry.item.id && found.kind == entry.item.kind => {}
            _ => hidden.push(entry.path.clone()),
        }
    }
    if hidden.is_empty() {
        return Ok(());
    }
    Err(MoveError::HiddenChanges(hidden))
}

async fn refuse_special(git: &Git, mut special: Vec<String>) -> Result<()> {
    if special.is_empty() {
        return Ok(());
    }
    let input = special.join("\0") + "\0";
    let args = ["check-ignore", "-z", "--stdin"];
    let ran = git.run(&args, Some(input.as_bytes())).await?;
    // 1: none of them is ignored.
    if !matches!(ran.status.code(), Some(0 | 1)) {
        let why = String::from_utf8_lossy(&ran.stderr);
        return Err(MoveError::Failed(format!(
            "git check-ignore: {}",
            why.trim()
        )));
    }
    let ignored = String::from_utf8_lossy(&ran.stdout).into_owned();
    let ignored: HashSet<_> = ignored.split('\0').collect();
    special.retain(|path| !ignored.contains(path.as_str()));
    if special.is_empty() {
        return Ok(());
    }
    Err(MoveError::SpecialFiles(special))
}

/// A look at every folder that is not ignored, for what git passes over
/// without a word: repositories inside this one, special files, folders it
/// may not read, and anything else it does not list.
struct Walk<'a> {
    root: &'a Path,
    known: HashSet<&'a str>,
    skipped: HashSet<&'a str>,
}
#[derive(Default)]
struct Walked {
    special: Vec<String>,
    unknown: Vec<String>,
    empty: Vec<String>,
}
impl Walk<'_> {
    /// `identity`: which file or folder a name leads to here, as [`unmatched`]
    /// wants it.
    fn run<Id: Eq + std::hash::Hash>(
        &self,
        identity: impl Fn(&str) -> Option<Id>,
    ) -> Result<Walked> {
        let mut walked = Walked::default();
        let mut listed = HashSet::new();
        let mut skipped: HashSet<_> = self.skipped.iter().copied().filter_map(&identity).collect();
        let mut maybe_skipped = Vec::new();
        let mut folders = vec![String::new()];
        loop {
            let Some(folder) = folders.pop() else {
                if maybe_skipped.is_empty() {
                    break;
                }
                // Now that every name is seen: which are not to be skipped?
                let unseen = self.skipped.iter().filter(|path| !listed.contains(**path));
                let found = std::mem::take(&mut maybe_skipped);
                folders = unmatched(found, unseen.copied(), &identity);
                skipped.clear();
                continue;
            };
            let read =
                |error| MoveError::reading(if folder.is_empty() { "." } else { &folder }, error);
            let mut empty = true;
            for entry in std::fs::read_dir(self.root.join(&folder)).map_err(read)? {
                let entry = entry.map_err(read)?;
                empty = false;
                let name = entry.file_name();
                let name = name.to_str().ok_or_else(|| MoveError::BadPath {
                    path: entry.path().to_string_lossy().into_owned(),
                    why: "it is not UTF-8".into(),
                })?;
                if folder.is_empty() && name == ".git" {
                    continue;
                }
                if name == ".git" {
                    return Err(MoveError::NestedRepositories(vec![folder]));
                }
                let path = if folder.is_empty() {
                    name.to_owned()
                } else {
                    format!("{folder}/{name}")
                };
                let kind = entry.file_type().map_err(read)?;
                if self.skipped.contains(path.as_str()) {
                    listed.insert(path);
                    continue;
                }
                if kind.is_dir() && identity(&path).is_some_and(|id| skipped.contains(&id)) {
                    maybe_skipped.push(path);
                } else if kind.is_dir() {
                    folders.push(path);
                } else if !kind.is_file() && !kind.is_symlink() {
                    walked.special.push(path);
                } else if self.known.contains(path.as_str()) {
                    listed.insert(path);
                } else {
                    walked.unknown.push(path);
                }
            }
            if empty && !folder.is_empty() {
                walked.empty.push(folder);
            }
        }
        // A file system that is free with case or Unicode spelling lists other
        // names than git keeps.
        if !walked.unknown.is_empty() {
            let unseen = self.known.iter().filter(|path| !listed.contains(**path));
            walked.unknown = unmatched(walked.unknown, unseen.copied(), &identity);
        }
        walked.empty.sort();
        Ok(walked)
    }
}

/// Those of `on_disk` that are none of the `known` names under another
/// spelling. `known`: names git has that no folder lists. `identity`: which
/// file a name leads to here. Two that lead to one known name are both in the
/// answer: git speaks of one of them only.
fn unmatched<'a, Id: Eq + std::hash::Hash>(
    on_disk: Vec<String>,
    known: impl Iterator<Item = &'a str>,
    identity: impl Fn(&str) -> Option<Id>,
) -> Vec<String> {
    let mut claims: HashMap<Id, usize> =
        known.filter_map(&identity).map(|file| (file, 0)).collect();
    let on_disk: Vec<_> = on_disk
        .into_iter()
        .map(|path| (identity(&path), path))
        .collect();
    for (file, _) in &on_disk {
        if let Some(count) = file.as_ref().and_then(|file| claims.get_mut(file)) {
            *count += 1;
        }
    }
    let matched = |file: &Option<Id>| file.as_ref().and_then(|file| claims.get(file)) == Some(&1);
    let mut unmatched: Vec<_> = on_disk
        .into_iter()
        .filter(|(file, _)| !matched(file))
        .map(|(_, path)| path)
        .collect();
    unmatched.sort();
    unmatched
}

/// The file that `path` leads to with no link on the way.
#[cfg(unix)]
fn identity(repo: &Repo, path: &str) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = below_folders(repo, path)?;
    Some((metadata.dev(), metadata.ino()))
}
/// Here only the case of a name can differ.
#[cfg(not(unix))]
fn identity(repo: &Repo, path: &str) -> Option<String> {
    below_folders(repo, path).map(|_| path.to_lowercase())
}
fn below_folders(repo: &Repo, path: &str) -> Option<Metadata> {
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    if !folder.is_empty() {
        real_folder(&repo.root, folder)?;
    }
    std::fs::symlink_metadata(repo.root.join(path)).ok()
}

/// `path` below `root`, if every part of it is a folder and none is a link.
pub(super) fn real_folder(root: &Path, path: &str) -> Option<PathBuf> {
    let mut folder = root.to_owned();
    for part in path.split('/') {
        folder.push(part);
        let metadata = std::fs::symlink_metadata(&folder).ok()?;
        if !metadata.is_dir() {
            return None;
        }
    }
    Some(folder)
}

/// Tells a name from another case of it that the disk takes for the same, by
/// what `list` answers for each folder.
struct Spelling<L> {
    list: L,
    /// The names in a folder, as they are and in small letters.
    folders: HashMap<String, [HashSet<String>; 2]>,
}
impl<L: Fn(&str) -> Vec<String>> Spelling<L> {
    fn new(list: L) -> Self {
        Self {
            list,
            folders: HashMap::new(),
        }
    }

    /// Whether no folder on the way to `path` lists its next part in another
    /// case only. A part that is not listed at all is left to who reads it.
    fn is(&mut self, path: &str) -> bool {
        let mut start = 0;
        path.split('/').all(|part| {
            let folder = path[..start].trim_end_matches('/');
            start += part.len() + 1;
            if !self.folders.contains_key(folder) {
                let names = (self.list)(folder);
                let small = names.iter().map(|name| name.to_lowercase()).collect();
                let names = [names.into_iter().collect(), small];
                self.folders.insert(folder.to_owned(), names);
            }
            let [names, small] = &self.folders[folder];
            names.contains(part) || !small.contains(&part.to_lowercase())
        })
    }
}

/// Read these files, a few at a time. One that is not there has no answer.
fn read_all(repo: &Repo, wanted: &[(&str, Option<FileKind>)]) -> Result<Vec<(String, Found)>> {
    const AT_ONCE: usize = 4;
    let next = AtomicUsize::new(0);
    let read = || -> Result<Vec<(String, Found)>> {
        let mut found = Vec::new();
        let mut folders = HashSet::new();
        while let Some((path, indexed)) = wanted.get(next.fetch_add(1, Ordering::Relaxed)) {
            if let Some(file) = read_one(repo, path, *indexed, &mut folders)? {
                found.push(((*path).to_owned(), file));
            }
        }
        Ok(found)
    };
    std::thread::scope(|scope| {
        let threads: Vec<_> = (0..AT_ONCE).map(|_| scope.spawn(read)).collect();
        let mut all = Vec::new();
        for thread in threads {
            all.extend(thread.join().expect("reading files does not panic")?);
        }
        Ok(all)
    })
}

/// The file at `path`, or `None` where git takes it for deleted. `indexed`:
/// what the index has it as. `folders`: those known to be real folders.
fn read_one(
    repo: &Repo,
    path: &str,
    indexed: Option<FileKind>,
    folders: &mut HashSet<String>,
) -> Result<Option<Found>> {
    // Through a link it would be some other file.
    for (end, _) in path.match_indices('/') {
        let folder = &path[..end];
        if !folders.contains(folder) {
            if !look(repo, folder)?.is_some_and(|m| m.is_dir()) {
                return Ok(None);
            }
            folders.insert(folder.to_owned());
        }
    }
    let Some(metadata) = look(repo, path)? else {
        return Ok(None);
    };
    let file = repo.root.join(path);
    if metadata.is_dir() {
        return Ok(None);
    }
    if metadata.is_symlink() {
        let target = std::fs::read_link(&file).map_err(|e| MoveError::reading(path, e))?;
        let text = link_text(&target).ok_or_else(|| MoveError::BadPath {
            path: path.to_owned(),
            why: "the link's target is not UTF-8".into(),
        })?;
        let size = text.len() as u64;
        return Ok(Some(named(
            repo,
            FileKind::Link,
            size,
            &mut &text[..],
            path,
        )?));
    }
    if !metadata.is_file() {
        return Err(MoveError::SpecialFiles(vec![path.to_owned()]));
    }
    let kind = match indexed {
        Some(FileKind::Link) if !repo.links => FileKind::Link,
        Some(FileKind::Executable) if !repo.file_modes => FileKind::Executable,
        _ if repo.file_modes && executable(&metadata) => FileKind::Executable,
        _ => FileKind::File,
    };
    let mut content = std::fs::File::open(&file).map_err(|e| MoveError::reading(path, e))?;
    Ok(Some(named(repo, kind, metadata.len(), &mut content, path)?))
}

fn look(repo: &Repo, path: &str) -> Result<Option<Metadata>> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match std::fs::symlink_metadata(repo.root.join(path)) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if matches!(error.kind(), NotFound | NotADirectory) => Ok(None),
        Err(error) => Err(MoveError::reading(path, error)),
    }
}

pub(super) fn named(
    repo: &Repo,
    kind: FileKind,
    size: u64,
    content: &mut dyn Read,
    path: &str,
) -> Result<Found> {
    let (id, sha256, read) = if repo.format == "sha256" {
        hashes::<sha2::Sha256>(size, content)
    } else {
        hashes::<sha1::Sha1>(size, content)
    }
    .map_err(|error| MoveError::reading(path, error))?;
    if read != size {
        return Err(MoveError::Changed);
    }
    Ok(Found {
        kind,
        id,
        size,
        sha256,
    })
}

/// The id git gives this content, its SHA-256, and how much there was.
fn hashes<D: Digest>(size: u64, content: &mut dyn Read) -> std::io::Result<(String, String, u64)> {
    let mut blob = D::new();
    blob.update(format!("blob {size}\0"));
    let mut plain = sha2::Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut total = 0;
    loop {
        let count = match content.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        blob.update(&buffer[..count]);
        plain.update(&buffer[..count]);
        total += count as u64;
    }
    Ok((hex(&blob.finalize()), hex(&plain.finalize()), total))
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(unix)]
fn executable(metadata: &Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o100 != 0
}
#[cfg(not(unix))]
fn executable(_: &Metadata) -> bool {
    false
}

#[cfg(unix)]
pub(super) fn link_text(target: &Path) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    Some(target.as_os_str().as_bytes().to_vec())
}
#[cfg(not(unix))]
pub(super) fn link_text(target: &Path) -> Option<Vec<u8>> {
    Some(target.to_str()?.replace('\\', "/").into_bytes())
}

/// Files whose bytes are not the staged ones only because `core.autocrlf` is
/// set on this machine. A conversion that `.gitattributes` asks for is not
/// one of these: the other machine does the same.
async fn converted_by_settings(
    repo: &Repo,
    staged: &Tree,
    working: &BTreeMap<String, Found>,
) -> Result<Vec<String>> {
    let plain = |kind| matches!(kind, FileKind::File | FileKind::Executable);
    let different: Vec<_> = working
        .iter()
        .filter_map(|(path, found)| {
            let item = staged.get(path)?;
            (plain(found.kind) && plain(item.kind) && found.id != item.id)
                .then_some((path, &item.id))
        })
        .collect();
    if different.is_empty() {
        return Ok(Vec::new());
    }
    let input: Vec<u8> = different
        .iter()
        .flat_map(|(path, _)| quoted(path))
        .collect();
    let git = repo.git.config(&["core.safecrlf=false"]);
    let args = ["hash-object", "--stdin-paths"];
    let here = git.text(&args, Some(&input)).await?;
    let elsewhere = git.config(&["core.autocrlf=false"]);
    let elsewhere = elsewhere.text(&args, Some(&input)).await?;
    Ok(different
        .into_iter()
        .zip(here.lines().zip(elsewhere.lines()))
        .filter(|((_, id), (here, elsewhere))| here == id && elsewhere != id)
        .map(|((path, _), _)| path.clone())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A disk that takes every case of a name for one and lists the names it
    /// was given.
    fn folding<'a>(files: &'a [&'a str]) -> impl Fn(&str) -> Option<String> + 'a {
        |path| {
            let path = path.to_lowercase();
            let there = files.iter().any(|file| file.to_lowercase() == path);
            there.then_some(path)
        }
    }

    #[test]
    fn a_file_is_known_by_another_spelling_only_once() {
        let left = |disk: &[&str], known: &[&str]| {
            let on_disk = disk.iter().map(|path| (*path).to_owned()).collect();
            unmatched(on_disk, known.iter().copied(), folding(disk))
        };
        assert_eq!(left(&["Dir/A"], &["dir/a"]), [""; 0]);
        assert_eq!(left(&["Dir/A", "new"], &["dir/a", "gone"]), ["new"]);
        // Two in a folder that does tell them apart.
        assert_eq!(left(&["a.TXT", "A.txt"], &["a.txt"]), ["A.txt", "a.TXT"]);
    }

    #[test]
    fn a_skipped_folder_is_not_entered_under_another_spelling() {
        let dir = tempfile::tempdir().unwrap();
        // As a disk may list `caf\u{e9}/lib`, which git speaks of.
        let listed = "cafe\u{301}/lib";
        std::fs::create_dir_all(dir.path().join(listed).join("nested/.git")).unwrap();
        let walk = Walk {
            root: dir.path(),
            known: HashSet::new(),
            skipped: HashSet::from(["caf\u{e9}/lib"]),
        };
        let composed = |path: &str| Some(path.replace("e\u{301}", "\u{e9}"));
        let walked = walk.run(composed).unwrap();
        assert_eq!((walked.unknown, walked.empty), (vec![], vec![]));
        // Another folder than the skipped one is.
        let nested = MoveError::NestedRepositories(vec![format!("{listed}/nested")]);
        let apart = |path: &str| Some(path.to_owned());
        assert_eq!(walk.run(apart).err(), Some(nested.clone()));
        // One of two that claim to be it may hold work.
        std::fs::create_dir_all(dir.path().join("other")).unwrap();
        let same = |path: &str| (path != "cafe\u{301}").then_some(());
        assert_eq!(walk.run(same).err(), Some(nested));
    }

    #[test]
    fn a_name_is_the_one_its_folder_lists() {
        let mut spelling = Spelling::new(|folder: &str| {
            let names: &[&str] = match folder {
                "" => &["readme", "Dir", "ünï"],
                "Dir" | "dir" => &["a"],
                _ => &[],
            };
            names.iter().map(|name| (*name).to_owned()).collect()
        });
        for path in ["readme", "Dir/a", "ünï", "gone", "gone/too"] {
            assert!(spelling.is(path), "{path}");
        }
        for path in ["README", "dir/a", "Dir/A", "ÜNÏ"] {
            assert!(!spelling.is(path), "{path}");
        }
    }
}
