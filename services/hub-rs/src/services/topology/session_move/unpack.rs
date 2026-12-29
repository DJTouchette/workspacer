//! The target's side: check what arrived, make a new worktree from it, and
//! read that back to prove it identical.
//!
//! What a crash can leave is a record in `<git dir>/workspacer-moves`, a
//! locked worktree, its new branch, and a pack of objects nothing refers to,
//! which git collects in time. [`cleanup`] removes the first three.
use super::{
    DATA_FILE, FileKind, MANIFEST_VERSION, MAX_BYTES, Manifest, MoveError, Result, SentFile,
    git::{Git, Item, Tree, batches},
    have::commits,
    names,
    pack::copy_hashed,
    scan::{Reading, Repo, Scan, hex, real_folder, scan},
};
use crate::services::{
    platform::{atomic_json, blocking, paths},
    workspace::worktrees::{record_allocation, review_worktree, slug},
};
use claudemon::daemon::WorktreeMaintenance;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

/// The worktree a move arrived in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Unpacked {
    pub path: PathBuf,
    /// The folder in it that was packed, every part of which is a real folder
    /// and no link; `path` itself where there is no such folder.
    pub folder: PathBuf,
    /// Whether the packed folder did not arrive, as one that is empty or
    /// ignored does not.
    pub subfolder_missing: bool,
    pub branch: String,
    pub head: String,
    /// Computed from what is on disk here. Equal to the manifest's, and to
    /// what [`super::fingerprint`] answers for the original while that has
    /// not changed.
    pub digest: String,
    /// Files whose executable bit this machine's file system cannot hold.
    pub executable_bits_lost: Vec<String>,
    /// Whether an earlier call with the same id made it.
    pub already_there: bool,
}

/// What this machine keeps of a move, written before anything is made.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    path: PathBuf,
    branch: String,
    head: String,
    digest: String,
    executable_bits_lost: Vec<String>,
    done: bool,
}

/// Work that arrived and was found to be what the manifest says.
struct Arrived {
    committed: Tree,
    staged: Tree,
    working: Tree,
    sizes: BTreeMap<String, u64>,
    private: Private,
}

/// See [`Manifest::private`].
struct Private(HashSet<String>);
impl Private {
    fn holds(&self, path: &str) -> bool {
        let mut ends = path.match_indices('/').map(|(at, _)| at);
        self.0.contains(".")
            || self.0.contains(path)
            || ends.any(|end| self.0.contains(&path[..end]))
    }
}

/// Unpack the data file in `data` as a new worktree and branch of the project
/// that `project` is in. `worktrees`: the folder the hub makes its worktrees
/// in (`Worktrees::root`). `id` names the move: the same one again answers the
/// worktree that is there, as long as it is still as it arrived. Whatever
/// fails, nothing that was there before has changed.
pub async fn unpack(
    project: &Path,
    manifest: &Manifest,
    data: &Path,
    id: &str,
    worktrees: &Path,
) -> Result<Unpacked> {
    unpack_with(project, manifest, data, id, worktrees, &|_| Ok(())).await
}

/// [`unpack`], with `before_check` run on the filled worktree.
pub(super) async fn unpack_with(
    project: &Path,
    manifest: &Manifest,
    data: &Path,
    id: &str,
    worktrees: &Path,
    before_check: &(dyn Fn(&Path) -> Result<()> + Sync),
) -> Result<Unpacked> {
    let moves = Moves::open(project, id).await?;
    let repo = &moves.repo;
    check_manifest(manifest, repo)?;
    moves.remove_waiting()?;
    if let Some(record) = moves.record()? {
        if record.digest != manifest.digest || record.head != manifest.head {
            return Err(MoveError::DifferentMove);
        }
        if record.done && std::fs::symlink_metadata(&record.path).is_ok() {
            return again(&moves, &record, manifest).await;
        }
        moves.remove(&record).await?;
    }
    if review_worktree(&repo.root) {
        return Err(MoveError::UnderReview);
    }
    if repo.git.flag("core.sparseCheckout", false).await? {
        return Err(MoveError::SparseCheckout);
    }
    let present = commits(&repo.git, &repo.format, &manifest.bases).await?;
    let absent: Vec<_> = manifest
        .bases
        .iter()
        .filter(|base| !present.contains(base))
        .cloned()
        .collect();
    if !absent.is_empty() {
        return Err(MoveError::MissingCommits(absent));
    }

    // Objects are looked at here first, and join the project's only when
    // everything about them is in order.
    let waiting = tempfile::Builder::new()
        .prefix(&format!("{id}."))
        .tempdir_in(&moves.folder)?;
    let packed = receive(manifest, data, waiting.path())?;
    let git = repo
        .git
        .objects(waiting.path(), Some(&repo.object_store().await?))?;
    let args = ["index-pack", "--strict", &paths::git_argument(&packed)?];
    if let Err(error) = git.bytes(&args, None).await {
        return Err(incomplete(repo, format!("the objects do not hold up ({error})")).await);
    }
    let arrived = inspect(&git, repo, manifest).await?;

    let parent = destination_folder(worktrees, repo)?;
    if blocking(|| folds_case(&parent))?
        && let Some(names) = names::colliding(arrived.working.keys().map(String::as_str))
    {
        return Err(MoveError::Collision(names));
    }
    let secret = manifest
        .files
        .iter()
        .any(|file| arrived.private.holds(&file.path));
    install(&packed, &repo.object_store().await?, secret)?;

    let record = moves.begin(manifest, &parent).await?;
    let made = async {
        fill(&moves, &record, manifest, &arrived, worktrees).await?;
        before_check(&record.path)?;
        let done = Record {
            executable_bits_lost: verify(&record, manifest, Some(&arrived)).await?,
            done: true,
            ..record.clone()
        };
        moves.write(&done)?;
        Ok(done)
    }
    .await;
    match made {
        Ok(done) => {
            moves.unlock(&done).await;
            Ok(done.answer(false, manifest))
        }
        Err(error) => Err(match moves.remove(&record).await {
            Ok(()) => error,
            Err(left) => MoveError::Failed(format!(
                "{error} What was made for it at {} could not be removed: {left}",
                record.path.display()
            )),
        }),
    }
}

/// Remove what an interrupted [`unpack`] of this id left in `project`. A
/// worktree that arrived whole is somebody's work by now and stays: only the
/// record of one whose folder is gone is dropped. Whether anything was removed.
pub async fn cleanup(project: &Path, id: &str) -> Result<bool> {
    let moves = Moves::open(project, id).await?;
    let mut removed = moves.remove_waiting()?;
    if let Some(record) = moves.record()? {
        if record.done && std::fs::symlink_metadata(&record.path).is_ok() {
            moves.unlock(&record).await;
        } else {
            moves.remove(&record).await?;
            removed = true;
        }
    }
    Ok(removed)
}

/// Remove everything the move `id` made in `project`, a worktree that arrived
/// whole and its branch included, as long as nobody has touched it: `left` is
/// what [`super::traces`] said when this hub last did something there. Without
/// it the worktree must hold what arrived and nothing else. Otherwise
/// [`MoveError::AlreadyInUse`], and nothing is removed. The caller makes sure
/// that no session runs in it.
pub async fn discard(project: &Path, id: &str, left: Option<&str>) -> Result<()> {
    let moves = Moves::open(project, id).await?;
    moves.remove_waiting()?;
    let Some(record) = moves.record()? else {
        return Ok(());
    };
    if !record.done || std::fs::symlink_metadata(&record.path).is_err() {
        return moves.remove(&record).await;
    }
    let used = || MoveError::AlreadyInUse(record.path.display().to_string());
    let own = Repo::open(&record.path).await.map_err(|_| used())?;
    // Nothing starts in it from here on.
    let _lease = WorktreeMaintenance::acquire_git_dir(&own.git_dir).map_err(|_| used())?;
    let untouched = match left {
        Some(left) => super::traces(&record.path)
            .await
            .is_ok_and(|now| now == left),
        None => {
            let look = super::look(&record.path).await;
            look.is_ok_and(|look| look.stays_behind.ignored.names.count == 0)
                && super::fingerprint(&record.path)
                    .await
                    .is_ok_and(|now| now.digest == record.digest)
        }
    };
    if !untouched || moves.branch_is_untouched(&record).await? != Some(true) {
        return Err(used());
    }
    let path = paths::git_argument(&record.path)?;
    let args = ["worktree", "remove", "--force", "--force", &path];
    moves.repo.git.text(&args, None).await?;
    let reference = format!("refs/heads/{}", record.branch);
    let args = ["update-ref", "-d", &reference, &record.head];
    moves.repo.git.text(&args, None).await?;
    Ok(std::fs::remove_file(moves.file())?)
}

impl Record {
    fn answer(self, already_there: bool, manifest: &Manifest) -> Unpacked {
        let subfolder = &manifest.subfolder;
        let folder = match subfolder.is_empty() {
            true => Some(self.path.clone()),
            false => real_folder(&self.path, subfolder),
        };
        Unpacked {
            subfolder_missing: folder.is_none(),
            folder: folder.unwrap_or_else(|| self.path.clone()),
            path: self.path,
            branch: self.branch,
            head: self.head,
            digest: self.digest,
            executable_bits_lost: self.executable_bits_lost,
            already_there,
        }
    }
}

/// The records of the moves that arrived in a repository, held by one call at
/// a time across every process.
struct Moves {
    repo: Repo,
    folder: PathBuf,
    id: String,
    _lock: std::fs::File,
}

impl Moves {
    async fn open(project: &Path, id: &str) -> Result<Self> {
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        if id.is_empty() || id.len() > 64 || id.starts_with('-') || !id.bytes().all(plain) {
            return Err(MoveError::BadMoveId);
        }
        let repo = Repo::open(project).await?;
        let folder = repo.common_dir.join("workspacer-moves");
        std::fs::create_dir_all(&folder).map_err(|error| MoveError::at(&folder, error))?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(folder.join("lock"))?;
        let mut tries = 0;
        while let Err(error) = fs2::FileExt::try_lock_exclusive(&lock) {
            if error.raw_os_error() != fs2::lock_contended_error().raw_os_error() {
                return Err(error.into());
            }
            tries += 1;
            if tries > 100 {
                return Err(MoveError::Busy);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(Self {
            repo,
            folder,
            id: id.to_owned(),
            _lock: lock,
        })
    }

    fn file(&self) -> PathBuf {
        self.folder.join(format!("{}.json", self.id))
    }

    fn record(&self) -> Result<Option<Record>> {
        match std::fs::read(self.file()) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|error| MoveError::Failed(format!("the record of this move: {error}"))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn write(&self, record: &Record) -> Result<()> {
        let value = serde_json::to_value(record).map_err(anyhow::Error::from)?;
        Ok(atomic_json(&self.file(), &value, true)?)
    }

    /// What marks a branch and a worktree as made by this move, in the
    /// branch's reflog and as the reason the worktree is locked.
    fn mark(&self) -> String {
        format!("workspacer move {}", self.id)
    }

    /// Choose a free name, record it, and make the branch.
    async fn begin(&self, manifest: &Manifest, parent: &Path) -> Result<Record> {
        let git = &self.repo.git;
        let original = match &manifest.branch {
            Some(branch) => branch.strip_prefix("wks/").unwrap_or(branch).to_owned(),
            None => format!("detached-{}", &manifest.head[..12]),
        };
        let mut name = slug(&original);
        let reference = format!("refs/heads/wks/{name}");
        let valid = git.ask(&["check-ref-format", &reference]).await?.is_some();
        if !valid || !names::windows_allows(&name) {
            name = "moved".into();
        }
        for attempt in 0..5 {
            let branches = branches(git).await?;
            let taken = |branch: &str| {
                let below = format!("{branch}/");
                branches
                    .iter()
                    .any(|other| other == branch || other.starts_with(&below))
            };
            // Git keeps no branch below another one.
            let prefix = if branches.contains("wks") {
                "wks-"
            } else {
                "wks/"
            };
            let name = match attempt {
                0 => name.clone(),
                _ => format!("{name}-{}", &uuid::Uuid::new_v4().simple().to_string()[..4]),
            };
            let record = Record {
                path: parent.join(&name),
                branch: format!("{prefix}{name}"),
                head: manifest.head.clone(),
                digest: manifest.digest.clone(),
                executable_bits_lost: Vec::new(),
                done: false,
            };
            let reference = format!("refs/heads/{}", record.branch);
            if std::fs::symlink_metadata(&record.path).is_ok() || taken(&record.branch) {
                continue;
            }
            self.write(&record)?;
            // An old value of zeros: only if there is no such branch.
            let none = "0".repeat(manifest.head.len());
            let mark = self.mark();
            let args = [
                "update-ref",
                "--create-reflog",
                "-m",
                &mark,
                &reference,
                &manifest.head,
                &none,
            ];
            if let Err(error) = git.text(&args, None).await {
                std::fs::remove_file(self.file())?;
                // Somebody else may have made a branch in the way just now.
                if self::branches(git).await? != branches {
                    continue;
                }
                return Err(error);
            }
            return Ok(record);
        }
        Err(MoveError::NoFreeName)
    }

    /// Git's directory for the worktree at `path`, if this move locked it.
    fn locked(&self, path: &Path) -> Option<PathBuf> {
        let entries = std::fs::read_dir(self.repo.common_dir.join("worktrees")).ok()?;
        entries.flatten().map(|entry| entry.path()).find(|own| {
            let read = |name: &str| std::fs::read_to_string(own.join(name)).unwrap_or_default();
            let folder = PathBuf::from(read("gitdir").trim());
            folder
                .parent()
                .and_then(|folder| paths::canonicalize(folder).ok())
                .is_some_and(|folder| folder == path)
                && read("locked").trim() == self.mark()
        })
    }

    async fn unlock(&self, record: &Record) {
        let unlocked = async {
            if self.locked(&record.path).is_some() {
                let path = paths::git_argument(&record.path)?;
                let args = ["worktree", "unlock", &path];
                self.repo.git.text(&args, None).await?;
            }
            Ok::<_, MoveError>(())
        };
        if let Err(error) = unlocked.await {
            tracing::warn!(%error, "a worktree that arrived was left locked");
        }
    }

    /// Remove the worktree and the branch of `record`, each only if it carries
    /// this move's mark, then the record. Refused where something was
    /// committed there. One that is done has nothing to remove but the record.
    async fn remove(&self, record: &Record) -> Result<()> {
        if !record.done {
            let untouched = self.branch_is_untouched(record).await?;
            if self.locked(&record.path).is_some() {
                if untouched == Some(false) {
                    return Err(MoveError::AlreadyInUse(record.path.display().to_string()));
                }
                let path = paths::git_argument(&record.path)?;
                let args = ["worktree", "remove", "--force", "--force", &path];
                self.repo.git.text(&args, None).await?;
            }
            if untouched == Some(true) {
                let reference = format!("refs/heads/{}", record.branch);
                let args = ["update-ref", "-d", &reference, &record.head];
                self.repo.git.text(&args, None).await?;
            }
        }
        Ok(std::fs::remove_file(self.file())?)
    }

    /// Whether the branch of `record` is the one this move made and is still
    /// where it was put. `None` when there is no such branch.
    async fn branch_is_untouched(&self, record: &Record) -> Result<Option<bool>> {
        let git = &self.repo.git;
        let reference = format!("refs/heads/{}", record.branch);
        let exists = ["show-ref", "--verify", "--quiet", &reference];
        if git.ask(&exists).await?.is_none() {
            return Ok(None);
        }
        let last = [
            "log",
            "--walk-reflogs",
            "--max-count=1",
            "--format=%H %gs",
            &reference,
            "--",
        ];
        let last = git.text(&last, None).await?;
        Ok(Some(last == format!("{} {}", record.head, self.mark())))
    }

    /// Remove the objects an interrupted call was still looking at.
    fn remove_waiting(&self) -> Result<bool> {
        let mut removed = false;
        for entry in std::fs::read_dir(&self.folder)? {
            let entry = entry?;
            let ours = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix(&self.id))
                .is_some_and(|rest| rest.starts_with('.'));
            if ours && entry.file_type()?.is_dir() {
                std::fs::remove_dir_all(entry.path())?;
                removed = true;
            }
        }
        Ok(removed)
    }
}

/// The names of the local branches, in small letters: on some disks another
/// case of a name is in the way too.
async fn branches(git: &Git) -> Result<HashSet<String>> {
    let args = ["for-each-ref", "--format=%(refname)", "refs/heads"];
    let listed = git.text(&args, None).await?;
    Ok(listed
        .lines()
        .filter_map(|name| name.strip_prefix("refs/heads/"))
        .map(str::to_lowercase)
        .collect())
}

/// What it means that objects are missing: in a partial clone the project here
/// lacks them, and nothing is wrong with what arrived.
async fn incomplete(repo: &Repo, why: String) -> MoveError {
    let key = r"^(extensions\.partialclone|remote\..*\.promisor)$";
    match repo.git.ask(&["config", "--get-regexp", key]).await {
        Ok(None) => MoveError::Damaged(why),
        Ok(Some(_)) => MoveError::PartialClone,
        Err(error) => error,
    }
}

/// Everything a manifest can get wrong by itself.
fn check_manifest(manifest: &Manifest, repo: &Repo) -> Result<()> {
    if manifest.version != MANIFEST_VERSION {
        return Err(MoveError::UnknownVersion(manifest.version));
    }
    if manifest.object_format != repo.format {
        return Err(MoveError::ObjectFormat {
            ours: repo.format.clone(),
            theirs: manifest.object_format.clone(),
        });
    }
    let damaged = |why: &str| Err(MoveError::Damaged(why.into()));
    let ids = [
        &manifest.head,
        &manifest.staged_tree,
        &manifest.working_tree,
    ];
    if !ids
        .into_iter()
        .chain(&manifest.bases)
        .all(|id| names::is_object_id(id, &repo.format))
    {
        return damaged("it names an object that cannot be");
    }
    if manifest.bases.is_empty() {
        return damaged("it does not say what the work builds on");
    }
    if let Some(branch) = &manifest.branch
        && (branch.is_empty() || branch.len() > 1024 || branch.chars().any(char::is_control))
    {
        return damaged("its branch has no valid name");
    }
    if manifest.data.name != DATA_FILE {
        return damaged("it names another data file");
    }
    if !manifest.subfolder.is_empty() {
        names::check(&manifest.subfolder, cfg!(windows))?;
    }
    let bytes = manifest
        .files
        .iter()
        .try_fold(0u64, |sum, file| sum.checked_add(file.size))
        .unwrap_or(u64::MAX)
        .max(manifest.data.size);
    if bytes > MAX_BYTES {
        return Err(MoveError::TooLarge {
            bytes,
            limit: MAX_BYTES,
        });
    }
    Ok(())
}

/// Take a copy of the data file for our own, checked while it is copied. It
/// gets the name git gives a pack: the checksum at its end.
fn receive(manifest: &Manifest, data: &Path, waiting: &Path) -> Result<PathBuf> {
    blocking(|| {
        let source = data.join(DATA_FILE);
        let damaged = |why: &str| MoveError::Damaged(why.into());
        let metadata =
            std::fs::symlink_metadata(&source).map_err(|_| damaged("its data file is missing"))?;
        if !metadata.is_file() || metadata.len() != manifest.data.size {
            return Err(damaged("its data file has another size"));
        }
        let folder = waiting.join("pack");
        std::fs::create_dir(&folder)?;
        let first = folder.join("arriving");
        let mut copy = std::fs::File::create_new(&first)?;
        let mut source = std::fs::File::open(&source)?;
        let (size, sha256) = copy_hashed(&mut source, &mut copy)?;
        if size != manifest.data.size || sha256 != manifest.data.sha256 {
            return Err(damaged("its data file is not the one that was packed"));
        }
        copy.sync_all()?;
        drop(copy);
        use std::io::{Read, Seek, SeekFrom};
        let mut end = vec![0; manifest.head.len() / 2];
        source
            .seek(SeekFrom::End(-(end.len() as i64)))
            .and_then(|_| source.read_exact(&mut end))
            .map_err(|_| damaged("its data file is too short"))?;
        let packed = folder.join(format!("pack-{}.pack", hex(&end)));
        std::fs::rename(first, &packed)?;
        Ok(packed)
    })
}

/// Check that the objects are what the manifest says and complete, and that
/// every name in them may be written here.
async fn inspect(git: &Git, repo: &Repo, manifest: &Manifest) -> Result<Arrived> {
    let damaged = |why: String| MoveError::Damaged(why);
    for (id, kind) in [
        (&manifest.head, "commit"),
        (&manifest.staged_tree, "tree"),
        (&manifest.working_tree, "tree"),
    ] {
        let found = git.run(&["cat-file", "-t", id], None).await?;
        if !found.status.success() || found.stdout.trim_ascii() != kind.as_bytes() {
            return Err(damaged(format!("the {kind} {id} is not in it")));
        }
    }
    let trees = [
        manifest.head.as_str(),
        &manifest.staged_tree,
        &manifest.working_tree,
    ];
    let args = [
        "rev-list",
        "--objects",
        "--quiet",
        trees[0],
        trees[1],
        trees[2],
        "--not",
        "--all",
    ];
    if let Err(error) = git.bytes(&args, None).await {
        return Err(incomplete(repo, format!("objects are missing ({error})")).await);
    }
    let mut args = vec!["rev-list", "--max-count=1"];
    args.extend(manifest.bases.iter().map(String::as_str));
    args.extend(["--not", &manifest.head]);
    if !git.text(&args, None).await?.is_empty() {
        return Err(damaged("the work does not build on what it says".into()));
    }

    let committed = git.tree(&manifest.head).await?;
    let staged = git.tree(&manifest.staged_tree).await?;
    let working = git.tree(&manifest.working_tree).await?;
    let announced = manifest.intent_to_add.iter();
    for path in staged.keys().chain(working.keys()).chain(announced) {
        names::check(path, cfg!(windows))?;
    }
    let announced = |path: &String| working.contains_key(path) && !staged.contains_key(path);
    if !manifest.intent_to_add.iter().all(announced) {
        return Err(damaged("a file it announces is not there".into()));
    }
    let mut places: HashSet<&str> = HashSet::from(["."]);
    for path in working.keys() {
        let ends = path.match_indices('/').map(|(at, _)| at);
        places.extend(ends.chain([path.len()]).map(|end| &path[..end]));
    }
    let private = &manifest.private;
    if !private.iter().all(|path| places.contains(path.as_str())) {
        return Err(damaged("a private file it names is not there".into()));
    }
    let private = Private(private.iter().cloned().collect());
    let sizes = sizes(git, &working).await?;
    let sent: BTreeMap<_, _> = manifest.files.iter().map(|f| (&f.path, f)).collect();
    let differs = |(path, item): &(&String, &Item)| {
        item.kind != FileKind::Submodule && committed.get(*path) != Some(*item)
    };
    let expected: Vec<_> = working.iter().filter(differs).collect();
    let same = |(path, item): &(&String, &Item)| {
        sent.get(*path)
            .is_some_and(|file| file.kind == item.kind && sizes.get(*path) == Some(&file.size))
    };
    let deleted: Vec<_> = committed
        .keys()
        .filter(|path| !working.contains_key(*path))
        .collect();
    if expected.len() != manifest.files.len()
        || !expected.iter().all(same)
        || !deleted.into_iter().eq(&manifest.deleted)
    {
        return Err(damaged("its list of files is not what is in it".into()));
    }
    if let Some((path, _)) = working.iter().find(|(path, item)| {
        // Without links, git makes a small file of each one it tracks.
        item.kind == FileKind::Link
            && !repo.links
            && staged
                .get(*path)
                .is_none_or(|item| item.kind != FileKind::Link)
    }) {
        return Err(MoveError::LinksUnsupported(path.clone()));
    }
    Ok(Arrived {
        committed,
        staged,
        working,
        sizes,
        private,
    })
}

async fn sizes(git: &Git, tree: &Tree) -> Result<BTreeMap<String, u64>> {
    let files: Vec<_> = tree
        .iter()
        .filter(|(_, item)| item.kind != FileKind::Submodule)
        .collect();
    if files.is_empty() {
        return Ok(BTreeMap::new());
    }
    let input: String = files
        .iter()
        .map(|(_, item)| format!("{}\n", item.id))
        .collect();
    let args = ["cat-file", "--batch-check=%(objecttype) %(objectsize)"];
    let answer = git.text(&args, Some(input.as_bytes())).await?;
    files
        .into_iter()
        .zip(answer.lines())
        .map(|((path, _), line)| {
            let size = line
                .strip_prefix("blob ")
                .and_then(|size| size.parse().ok());
            size.map(|size| (path.clone(), size))
                .ok_or_else(|| MoveError::Damaged(format!("{path} is not a file in it")))
        })
        .collect()
}

/// `<worktrees>/<project>`, where the hub puts the worktrees of a project.
fn destination_folder(worktrees: &Path, repo: &Repo) -> Result<PathBuf> {
    let worktrees = paths::canonicalize(worktrees)?;
    let name = repo
        .root
        .file_name()
        .ok_or_else(|| MoveError::Failed("The project's folder has no name.".into()))?;
    let parent = worktrees.join(name);
    std::fs::create_dir_all(&parent).map_err(|error| MoveError::at(&parent, error))?;
    if paths::canonicalize(&parent)? != parent {
        return Err(MoveError::Failed(format!(
            "{} is a symbolic link.",
            parent.display()
        )));
    }
    Ok(parent)
}

/// Whether the file system at `folder` takes two cases of a name for one.
fn folds_case(folder: &Path) -> Result<bool> {
    let probe = tempfile::Builder::new()
        .prefix("workspacer-case-")
        .tempfile_in(folder)?;
    let name = probe.path().file_name().unwrap_or_default();
    let other = folder.join(name.to_string_lossy().to_uppercase());
    Ok(std::fs::symlink_metadata(other).is_ok())
}

/// Move the checked pack and its index into the project's objects, the index
/// last: git reads no pack without one. `secret`: it holds a file that only
/// its owner may read.
fn install(packed: &Path, store: &Path, secret: bool) -> Result<()> {
    let folder = store.join("pack");
    std::fs::create_dir_all(&folder)?;
    let name = packed.file_stem().unwrap_or_default();
    if folder.join(name).with_extension("idx").exists() {
        return Ok(());
    }
    for extension in ["pack", "rev", "idx"] {
        let from = packed.with_extension(extension);
        let to = folder.join(name).with_extension(extension);
        if !from.exists() {
            continue;
        }
        #[cfg(unix)]
        read_only(&from, secret)?;
        if std::fs::rename(&from, &to).is_err() {
            // The objects may be on another disk.
            let mut copy = tempfile::NamedTempFile::new_in(&folder)?;
            std::io::copy(&mut std::fs::File::open(&from)?, &mut copy)?;
            copy.as_file().sync_all()?;
            #[cfg(unix)]
            std::fs::set_permissions(copy.path(), std::fs::metadata(&from)?.permissions())?;
            copy.persist(&to).map_err(|error| error.error)?;
        }
        #[cfg(not(unix))]
        read_only(&to)?;
    }
    #[cfg(not(unix))]
    let _ = secret;
    Ok(())
}

#[cfg(unix)]
fn read_only(path: &Path, secret: bool) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(path)?.permissions();
    let kept = if secret { 0o400 } else { 0o444 };
    permissions.set_mode(permissions.mode() & kept);
    Ok(std::fs::set_permissions(path, permissions)?)
}
#[cfg(not(unix))]
fn read_only(path: &Path) -> Result<()> {
    let mut permissions = std::fs::metadata(path)?.permissions();
    permissions.set_readonly(true);
    Ok(std::fs::set_permissions(path, permissions)?)
}

/// Make the worktree of `record` and put everything in it.
async fn fill(
    moves: &Moves,
    record: &Record,
    manifest: &Manifest,
    arrived: &Arrived,
    worktrees: &Path,
) -> Result<()> {
    let path = paths::git_argument(&record.path)?;
    // Locked from its first moment: nothing prunes or cleans it, and a later
    // call can tell it is this move's.
    let mark = moves.mark();
    let args = [
        "worktree",
        "add",
        "--quiet",
        "--no-checkout",
        "--lock",
        "--reason",
        &mark,
        &path,
        &record.branch,
    ];
    moves.repo.git.text(&args, None).await?;
    #[cfg(unix)]
    if arrived.private.holds(".") {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&record.path, PermissionsExt::from_mode(0o700))?;
    }
    let new = Repo::open(&record.path).await?;
    let sent = manifest.files.iter().map(|file| file.path.as_str());
    write_files(&new, arrived, &sent.collect()).await?;

    let git = &new.git;
    git.text(&["read-tree", &manifest.staged_tree], None)
        .await?;
    if !manifest.intent_to_add.is_empty() {
        let input = manifest.intent_to_add.join("\0");
        let args = [
            "--literal-pathspecs",
            "add",
            "--intent-to-add",
            "--force",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ];
        // Or git takes it for a staged name in another case.
        let git = git.config(&["core.ignoreCase=false"]);
        git.text(&args, Some(input.as_bytes())).await?;
    }
    // Only so that git need not read every file again the next time. It
    // answers with an error when some differ, which they may.
    let args = ["update-index", "-q", "--refresh"];
    git.run(&args, None).await?;
    record_allocation(&new.git_dir, &new.root, &paths::canonicalize(worktrees)?)?;
    Ok(())
}

/// Write the files as they are stored, no filter or line-ending setting
/// applied. Every name must be new, so two names for one file cannot pass;
/// links come last, so that nothing is written through one.
async fn write_files(new: &Repo, arrived: &Arrived, sent: &HashSet<&str>) -> Result<()> {
    let mut folders = HashSet::new();
    let mut files = Vec::new();
    let mut links = Vec::new();
    for (path, item) in &arrived.working {
        make_folders(&new.root, path, item.kind, &arrived.private, &mut folders)?;
        match item.kind {
            FileKind::Submodule => {}
            FileKind::Link => links.push((path, item)),
            _ => files.push((path, item)),
        }
    }
    let size = |(path, _): &(&String, &Item)| arrived.sizes[*path];
    for batch in batches(files, size).into_iter().chain(batches(links, size)) {
        if let [(path, item)] = batch[..]
            && size(&(path, item)) > super::git::IN_MEMORY
            && item.kind != FileKind::Link
        {
            write_large(new, path, item, &arrived.private).await?;
            continue;
        }
        let ids: Vec<_> = batch.iter().map(|(_, item)| item.id.as_str()).collect();
        let contents = new.git.contents(&ids).await?;
        blocking(|| {
            for ((path, item), content) in batch.iter().zip(&contents) {
                if item.kind == FileKind::Link && new.links {
                    make_link(&new.root.join(path), content).map_err(|error| {
                        if error.kind() == std::io::ErrorKind::AlreadyExists {
                            MoveError::Collision(vec![(*path).clone()])
                        } else {
                            MoveError::LinksUnsupported((*path).clone())
                        }
                    })?;
                    continue;
                }
                let mut file = create(new, path, item.kind, &arrived.private)?;
                file.write_all(content)?;
                // The rest can be had from the commits again.
                if sent.contains(path.as_str()) {
                    file.sync_all()?;
                }
            }
            Ok::<_, MoveError>(())
        })?;
    }
    Ok(())
}

/// Make the folders `path` needs, each new or made here before.
fn make_folders<'a>(
    root: &Path,
    path: &'a str,
    kind: FileKind,
    private: &Private,
    made: &mut HashSet<&'a str>,
) -> Result<()> {
    let ends = path.match_indices('/').map(|(at, _)| at);
    // Git keeps an empty folder in the place of a submodule.
    let own = (kind == FileKind::Submodule).then_some(path.len());
    for end in ends.chain(own) {
        let folder = &path[..end];
        if made.insert(folder) {
            #[cfg_attr(not(unix), expect(unused_mut))]
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            if private.holds(folder) {
                std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            }
            #[cfg(not(unix))]
            let _ = private;
            builder
                .create(root.join(folder))
                .map_err(|error| new_name(folder, error))?;
        }
    }
    Ok(())
}

/// `path` could not be made. In a worktree that was empty, one that exists is
/// another spelling of a name that was written before it.
fn new_name(path: &str, error: std::io::Error) -> MoveError {
    if error.kind() == std::io::ErrorKind::AlreadyExists {
        return MoveError::Collision(vec![path.to_owned()]);
    }
    MoveError::at(Path::new(path), error)
}

fn create(new: &Repo, path: &str, kind: FileKind, private: &Private) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let all = if kind == FileKind::Executable {
            0o777
        } else {
            0o666
        };
        options.mode(if private.holds(path) {
            all & 0o700
        } else {
            all
        });
    }
    #[cfg(not(unix))]
    let _ = (kind, private);
    options
        .open(new.root.join(path))
        .map_err(|error| new_name(path, error))
}

/// A file too large to hold in memory: git writes it to a file of its own.
async fn write_large(new: &Repo, path: &str, item: &Item, private: &Private) -> Result<()> {
    let file = create(new, path, item.kind, private)?;
    let permissions = file.metadata()?.permissions();
    drop(file);
    let made = new.git.text(&["unpack-file", &item.id], None).await?;
    let made = new.root.join(made);
    std::fs::set_permissions(&made, permissions)?;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&made)?
        .sync_all()?;
    Ok(std::fs::rename(made, new.root.join(path))?)
}

#[cfg(unix)]
fn make_link(path: &Path, text: &[u8]) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(text), path)
}
#[cfg(windows)]
fn make_link(path: &Path, text: &[u8]) -> std::io::Result<()> {
    let text = std::str::from_utf8(text)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let target = text.replace('/', "\\");
    if path
        .parent()
        .is_some_and(|parent| leads_to_folder(parent, text))
    {
        std::os::windows::fs::symlink_dir(target, path)
    } else {
        std::os::windows::fs::symlink_file(target, path)
    }
}

/// Whether a link in `parent` with this text is one to a folder, which Windows
/// wants to know. It follows no link and leaves the disk alone unless `text`
/// is relative: to look at an address can call another computer.
#[cfg(any(windows, test))]
fn leads_to_folder(parent: &Path, text: &str) -> bool {
    if text.starts_with(['/', '\\']) || text.contains(':') {
        return false;
    }
    let mut at = parent.to_owned();
    let mut parts = text
        .split(['/', '\\'])
        .filter(|part| !matches!(*part, "" | "."))
        .peekable();
    while let Some(part) = parts.next() {
        if part == ".." {
            if !at.pop() {
                return false;
            }
            continue;
        }
        at.push(part);
        let Ok(metadata) = std::fs::symlink_metadata(&at) else {
            return false;
        };
        #[cfg(windows)]
        let link = std::os::windows::fs::FileTypeExt::is_symlink_dir(&metadata.file_type());
        #[cfg(not(windows))]
        let link = false;
        if !metadata.is_dir() {
            return link && parts.peek().is_none();
        }
    }
    true
}

/// Read the worktree of `record` back and compare all of it with the manifest,
/// and with `arrived` to say what differs. Answers the executable bits that
/// this file system did not keep.
async fn verify(
    record: &Record,
    manifest: &Manifest,
    arrived: Option<&Arrived>,
) -> Result<Vec<String>> {
    let repo = Repo::open(&record.path).await?;
    // What git may ignore here although it did not on the source.
    let mut expected: BTreeSet<_> = repo.git.tree(&manifest.head).await?.into_keys().collect();
    expected.extend(manifest.files.iter().map(|file| file.path.clone()));
    let scratch = tempfile::tempdir()?;
    let mut found = scan(&repo, scratch.path(), Reading::Arrived(&expected)).await?;
    let lost = if repo.file_modes {
        Vec::new()
    } else {
        forgive_executable_bits(&mut found, manifest)
    };

    let mut wrong = BTreeSet::new();
    if found.head != manifest.head || found.branch.as_ref() != Some(&record.branch) {
        wrong.insert("the branch".to_owned());
    }
    for file in &manifest.files {
        if !is_sent(&found, file) {
            wrong.insert(file.path.clone());
        }
    }
    if let Some(arrived) = arrived {
        wrong.extend(differences(&found, arrived));
    }
    if wrong.is_empty() && found.fingerprint(&repo.format).digest != manifest.digest {
        wrong.insert("something the list of files does not name".into());
    }
    if wrong.is_empty() {
        return Ok(lost);
    }
    Err(MoveError::NotIdentical(wrong.into_iter().collect()))
}

fn is_sent(found: &Scan, file: &SentFile) -> bool {
    found.working.get(&file.path).is_some_and(|found| {
        found.kind == file.kind && found.size == file.size && found.sha256 == file.sha256
    })
}

fn differences(found: &Scan, arrived: &Arrived) -> Vec<String> {
    let working: Tree = found
        .working
        .iter()
        .map(|(path, found)| {
            let (kind, id) = (found.kind, found.id.clone());
            (path.clone(), Item { kind, id })
        })
        .collect();
    let mut paths = Vec::new();
    for (is, should) in [
        (&working, &arrived.working),
        (&found.staged, &arrived.staged),
        (&found.committed, &arrived.committed),
    ] {
        paths.extend(
            is.keys()
                .chain(should.keys())
                .filter(|path| is.get(*path) != should.get(*path))
                .cloned(),
        );
    }
    paths
}

/// Where the file system has no executable bit, take the manifest's word for
/// it, and answer the files it matters for.
fn forgive_executable_bits(found: &mut Scan, manifest: &Manifest) -> Vec<String> {
    let mut lost = Vec::new();
    for file in &manifest.files {
        let Some(found) = found.working.get_mut(&file.path) else {
            continue;
        };
        let kinds = [file.kind, found.kind];
        if kinds.contains(&FileKind::File) && kinds.contains(&FileKind::Executable) {
            found.kind = file.kind;
            lost.push(file.path.clone());
        }
    }
    lost
}

/// The answer for a move that arrived before, if its worktree is still as it
/// was then.
async fn again(moves: &Moves, record: &Record, manifest: &Manifest) -> Result<Unpacked> {
    match verify(record, manifest, None).await {
        Ok(_) => {}
        Err(MoveError::Failed(why)) => return Err(MoveError::Failed(why)),
        Err(_) => {
            return Err(MoveError::AlreadyInUse(record.path.display().to_string()));
        }
    }
    moves.unlock(record).await;
    Ok(record.clone().answer(true, manifest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kind_of_a_link_is_found_without_following_one() {
        let dir = tempfile::tempdir().unwrap();
        let inside = dir.path().join("a/b");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::write(inside.join("file"), "").unwrap();
        let leads = |text: &str| leads_to_folder(&dir.path().join("a"), text);
        for folder in ["b", "./b/", "../a/b", "..\\a\\b", "."] {
            assert!(leads(folder), "{folder}");
        }
        let whole = inside.to_str().unwrap();
        for other in [
            "b/file",
            "gone",
            "b/gone/x",
            whole,
            "//host/share",
            "\\\\host\\share",
            "/",
            "\\??\\UNC\\host\\share",
            "C:\\",
            "C:b",
        ] {
            assert!(!leads(other), "{other}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&inside, dir.path().join("a/link")).unwrap();
            std::fs::create_dir(inside.join("c")).unwrap();
            assert!(!leads("link/c"));
        }
    }
}
