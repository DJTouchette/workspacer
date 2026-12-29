//! `search.files {cwd, query?, limit?}`: the files of a folder by name, for
//! the composer's `@` menu and the palette.
//!
//! The client asks on every pause in typing, so the hub keeps each folder's
//! list for a little while and matches here: a reply is a handful of paths,
//! never the tree. The walk is the `ignore` crate's (ripgrep's): it reads
//! `.gitignore` at every level, `.git/info/exclude` and the user's own
//! excludes, needs neither `rg` nor Git, and also serves a folder that is no
//! repository. It is bounded in files and time, and the reply says when it
//! was cut short.
mod rank;

use crate::Registrar;
use crate::services::platform::{owned_process, paths};
use anyhow::{Result, anyhow, bail};
use ignore::{WalkBuilder, WalkState};
use rank::File;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{Semaphore, watch},
    time::timeout_at,
};
use workspacer_kernel::methods;

/// Files kept per folder, and how long one walk may take: longer in a
/// repository, which a disk not read lately can need, than in a folder that
/// may be a whole home directory.
const MAX_FILES: usize = 400_000;
const REPOSITORY_TIME: Duration = Duration::from_secs(8);
const FOLDER_TIME: Duration = Duration::from_secs(4);
/// What a walk past its time gets to end by itself. After that it is stuck on
/// a disk that does not answer (a dead mount or link in the folder), and what
/// it found so far is the list.
const LATE: Duration = Duration::from_millis(250);
/// A folder that gave no list by then does not answer at all: others go on
/// without it.
const LIST_TIME: Duration = Duration::from_secs(10);
/// How long an answer may take: a walk, after one for another folder.
const PATIENCE: Duration = Duration::from_secs(9);
/// A list this young is used as it is; one that took long to make is used
/// longer, so typing in a huge folder never keeps it walking.
const FRESH: Duration = Duration::from_secs(2);
const FRESH_WALKS: u32 = 10;
/// How long an answer waits for a newer list before using the one at hand.
const GRACE: Duration = Duration::from_millis(300);
/// Lists unused for this long are dropped, and the longest unused ones beyond
/// this many folders or files in all.
const KEEP: Duration = Duration::from_secs(5 * 60);
const MAX_ROOTS: usize = 16;
const MAX_HELD: usize = 1_000_000;
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 100;
const MAX_QUERY: usize = 200;

/// Never listed, whatever the ignore files say.
const HIDDEN: &[&str] = &[".git", ".hg", ".svn", ".jj"];
/// Also left out where no repository says what is generated.
const GENERATED: &[&str] = &["node_modules", "__pycache__", ".venv", ".cache"];

pub(crate) fn install(registrar: &mut Registrar) {
    let finder = Arc::new(Finder::default());
    registrar.handler(methods::SEARCH_FILES, move |_, params| {
        let finder = finder.clone();
        async move { finder.find(params).await }
    });
}

/// A folder's files at one moment.
struct Listing {
    files: Vec<File>,
    /// The walk stopped at its limits.
    truncated: bool,
    made: Instant,
    took: Duration,
}

impl Listing {
    /// Old enough to be made again, `walks` times its cost from now.
    fn stale(&self, walks: u32) -> bool {
        self.made.elapsed() > FRESH.max(self.took * walks)
    }
}

struct Root {
    listing: watch::Sender<Option<Arc<Listing>>>,
    walking: AtomicBool,
    used: Mutex<Instant>,
    /// Held by the walk's own thread, which can outlive `walking` when the
    /// disk does not answer: no other is started until it ends.
    thread: Arc<()>,
}

impl Root {
    fn stuck(&self) -> bool {
        !self.walking.load(Ordering::Acquire) && Arc::strong_count(&self.thread) > 1
    }
    fn files(&self) -> usize {
        self.listing.borrow().as_ref().map_or(0, |l| l.files.len())
    }
}

struct Shared {
    roots: Mutex<HashMap<PathBuf, Arc<Root>>>,
    /// Two folders walk at a time.
    walks: Semaphore,
    /// Folders being looked up, by the path asked for, since when.
    lookups: Mutex<HashMap<PathBuf, Instant>>,
}

pub struct Finder {
    shared: Arc<Shared>,
    /// [`REPOSITORY_TIME`] and [`FOLDER_TIME`]; tests take less.
    times: (Duration, Duration),
    /// Ends a walk still running when the hub goes.
    stop: Arc<AtomicBool>,
}

impl Default for Finder {
    fn default() -> Self {
        Self {
            shared: Arc::new(Shared {
                roots: Default::default(),
                walks: Semaphore::new(2),
                lookups: Default::default(),
            }),
            times: (REPOSITORY_TIME, FOLDER_TIME),
            stop: Default::default(),
        }
    }
}

impl Drop for Finder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Finder {
    /// `search.files`. Paths are relative to `root` with `/` between the
    /// parts; `more` says other files match too, `truncated` that the folder
    /// is too large to list in full.
    pub async fn find(&self, params: Value) -> Result<Value> {
        let text = |key: &str| match params.get(key) {
            None | Some(Value::Null) => Ok(""),
            Some(Value::String(text)) => Ok(text.as_str()),
            Some(_) => Err(anyhow!("{key} must be text")),
        };
        let limit = match params.get("limit") {
            None | Some(Value::Null) => DEFAULT_LIMIT,
            Some(limit) => limit
                .as_u64()
                .filter(|n| *n > 0)
                .map(|n| n.min(MAX_LIMIT as u64) as usize)
                .ok_or_else(|| anyhow!("limit must be a positive whole number"))?,
        };
        let query: Arc<str> = text("query")?
            .chars()
            .take(MAX_QUERY)
            .collect::<String>()
            .into();
        let deadline = tokio::time::Instant::now() + PATIENCE;
        let slow = |_| anyhow!("the folder does not answer; try again later");
        let folder = timeout_at(deadline, self.folder(PathBuf::from(text("cwd")?)))
            .await
            .map_err(slow)??;
        let root = self.root(&folder);
        let listing = timeout_at(deadline, self.listing(&folder, &root))
            .await
            .map_err(slow)??;
        let first = answer(&folder, listing.clone(), query.clone(), limit);
        let mut reply = timeout_at(deadline, first).await.map_err(slow)??;
        // Maybe the file is newer than the list.
        if reply["files"].as_array().is_some_and(Vec::is_empty)
            && !query.trim().is_empty()
            && listing.stale(2)
            // No newer one comes while the disk does not answer.
            && !root.stuck()
        {
            self.walk(&folder, &root);
            let again = async {
                let newer = self.wait(&root, Some(&listing)).await?;
                answer(&folder, newer, query, limit).await.ok()
            };
            if let Ok(Some(newer)) = timeout_at(deadline, again).await {
                reply = newer;
            }
        }
        Ok(reply)
    }

    /// The folder `cwd` names. A disk that does not answer holds the thread
    /// asking it, so one that has not for a while is not asked again.
    async fn folder(&self, cwd: PathBuf) -> Result<PathBuf> {
        // One from the hub's own folder would name some other place.
        if !cwd.is_absolute() {
            bail!("cwd must be a full path");
        }
        {
            let mut lookups = self.shared.lookups.lock().unwrap();
            let since = lookups.entry(cwd.clone()).or_insert_with(Instant::now);
            if since.elapsed() > PATIENCE {
                bail!("{} does not answer", cwd.display());
            }
        }
        let shared = self.shared.clone();
        tokio::task::spawn_blocking(move || {
            let folder = paths::canonicalize(&cwd).map(|folder| (folder.is_dir(), folder));
            shared.lookups.lock().unwrap().remove(&cwd);
            let (is_dir, folder) = folder?;
            if !is_dir {
                bail!("{} is not a folder", folder.display());
            }
            Ok(folder)
        })
        .await?
    }

    fn root(&self, folder: &Path) -> Arc<Root> {
        let mut roots = self.shared.roots.lock().unwrap();
        forget_unused(&mut roots);
        if !roots.contains_key(folder) && roots.len() >= MAX_ROOTS {
            let oldest = roots
                .iter()
                .min_by_key(|(_, root)| (root.stuck(), *root.used.lock().unwrap()))
                .map(|(path, _)| path.clone());
            oldest.and_then(|path| roots.remove(&path));
        }
        let root = roots.entry(folder.to_owned()).or_insert_with(|| {
            Arc::new(Root {
                listing: watch::Sender::new(None),
                walking: AtomicBool::new(false),
                used: Mutex::new(Instant::now()),
                thread: Default::default(),
            })
        });
        *root.used.lock().unwrap() = Instant::now();
        root.clone()
    }

    /// The folder's files: from memory while fresh, else walked again, using
    /// the older list when that takes long.
    async fn listing(&self, folder: &Path, root: &Arc<Root>) -> Result<Arc<Listing>> {
        let held = root.listing.borrow().clone();
        match held {
            Some(held) if !held.stale(FRESH_WALKS) || root.stuck() => Ok(held),
            Some(held) => {
                self.walk(folder, root);
                let newer = tokio::time::timeout(GRACE, self.wait(root, Some(&held))).await;
                Ok(newer.ok().flatten().unwrap_or(held))
            }
            None if root.stuck() => bail!("{} does not answer", folder.display()),
            None => {
                self.walk(folder, root);
                self.wait(root, None)
                    .await
                    .ok_or_else(|| anyhow!("the files could not be listed"))
            }
        }
    }

    /// A list other than `held`, once there is one.
    async fn wait(&self, root: &Root, held: Option<&Arc<Listing>>) -> Option<Arc<Listing>> {
        let mut listing = root.listing.subscribe();
        let newer = listing.wait_for(|now| match (now, held) {
            (Some(now), Some(held)) => !Arc::ptr_eq(now, held),
            (now, _) => now.is_some(),
        });
        newer.await.ok()?.clone()
    }

    /// Walk `folder` unless a walk is on its way. It outlives the request:
    /// the next one uses what it found.
    fn walk(&self, folder: &Path, root: &Arc<Root>) {
        if root.stuck() || root.walking.swap(true, Ordering::AcqRel) {
            return;
        }
        let list = list(
            folder.to_owned(),
            self.stop.clone(),
            root.thread.clone(),
            self.times,
        );
        self.keep(folder, root, list, LIST_TIME);
    }

    /// Take what `list` finds for `folder`, if it ends within `time`.
    fn keep(
        &self,
        folder: &Path,
        root: &Arc<Root>,
        list: impl Future<Output = Option<Listing>> + Send + 'static,
        time: Duration,
    ) {
        let (folder, root, shared) = (folder.to_owned(), root.clone(), self.shared.clone());
        tokio::spawn(async move {
            let listing = match shared.walks.acquire().await {
                Ok(_permit) => tokio::time::timeout(time, list).await.ok().flatten(),
                Err(_) => None,
            };
            if let Some(listing) = listing {
                root.listing.send_replace(Some(Arc::new(listing)));
                forget_beyond(&mut shared.roots.lock().unwrap(), &folder, MAX_HELD);
            }
            root.walking.store(false, Ordering::Release);
            drop(root);
            tokio::time::sleep(KEEP + Duration::from_secs(1)).await;
            forget_unused(&mut shared.roots.lock().unwrap());
        });
    }
}

fn forget_unused(roots: &mut HashMap<PathBuf, Arc<Root>>) {
    // A stuck one is kept: walking its folder again would hang more threads.
    roots.retain(|_, root| root.stuck() || root.used.lock().unwrap().elapsed() < KEEP);
}

/// Drop the folders longest unused, never `keep`, until the rest hold at most
/// `most` files.
fn forget_beyond(roots: &mut HashMap<PathBuf, Arc<Root>>, keep: &Path, most: usize) {
    let mut held: usize = roots.values().map(|root| root.files()).sum();
    while held > most {
        let oldest = roots
            .iter()
            .filter(|(path, root)| *path != keep && root.files() > 0)
            .min_by_key(|(_, root)| *root.used.lock().unwrap())
            .map(|(path, _)| path.clone());
        let Some(root) = oldest.and_then(|path| roots.remove(&path)) else {
            return;
        };
        held -= root.files();
    }
}

async fn answer(
    folder: &Path,
    listing: Arc<Listing>,
    query: Arc<str>,
    limit: usize,
) -> Result<Value> {
    let folder = folder.to_owned();
    Ok(tokio::task::spawn_blocking(move || {
        let (hits, more) = rank::rank(&listing.files, &query, limit);
        let files: Vec<Value> = hits
            .into_iter()
            .map(|ix| &*listing.files[ix].path)
            // Gone since the walk.
            .filter(|path| folder.join(path).symlink_metadata().is_ok())
            .map(|path| json!({"path": path}))
            .collect();
        json!({
            "root": paths::plain_path(&folder.to_string_lossy()),
            "files": files,
            "more": more,
            "truncated": listing.truncated,
        })
    })
    .await?)
}

/// `thread` is held by whichever thread reads the disk. `times` are how long
/// a repository and any other folder may take.
async fn list(
    folder: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Arc<()>,
    times: (Duration, Duration),
) -> Option<Listing> {
    let started = Instant::now();
    let in_repository = {
        let (folder, thread) = (folder.clone(), thread.clone());
        tokio::task::spawn_blocking(move || {
            let _thread = thread;
            folder.ancestors().any(|dir| dir.join(".git").exists())
        })
        .await
        .ok()?
    };
    let time = if in_repository { times.0 } else { times.1 };
    let found = Arc::new(Found::default());
    let walk = {
        let (folder, found, thread) = (folder.clone(), found.clone(), thread.clone());
        tokio::task::spawn_blocking(move || {
            let _thread = thread;
            walk(&folder, in_repository, MAX_FILES, time, &stop, &found);
            // A folder its own repository ignores (dotfiles kept in the home
            // directory, say) is still what was asked about.
            if in_repository && found.is_empty() {
                let time = times.1.min(times.0.saturating_sub(started.elapsed()));
                self::walk(&folder, false, MAX_FILES, time, &stop, &found);
            }
        })
    };
    let (walk, tracked) = tokio::join!(tokio::time::timeout(time + LATE, walk), async {
        if in_repository {
            tracked_though_ignored(&folder).await
        } else {
            Vec::new()
        }
    });
    if let Ok(ended) = walk {
        ended.ok()?;
    } else {
        found.truncated.store(true, Ordering::Relaxed);
    }
    let mut files = found.take();
    if !tracked.is_empty() {
        let extra = tokio::task::spawn_blocking(move || {
            let _thread = thread;
            tracked
                .into_iter()
                .filter_map(|path| {
                    let modified = file_time(&std::fs::metadata(folder.join(&path)).ok()?)?;
                    Some(File::new(path, modified))
                })
                .collect::<Vec<_>>()
        });
        let left = time.saturating_sub(started.elapsed()).max(LATE);
        match tokio::time::timeout(left, extra).await {
            Ok(extra) => files.extend(extra.unwrap_or_default()),
            Err(_) => found.truncated.store(true, Ordering::Relaxed),
        }
    }
    files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    files.dedup_by(|a, b| a.path == b.path);
    Some(Listing {
        files,
        truncated: found.truncated.load(Ordering::Relaxed),
        made: Instant::now(),
        took: started.elapsed(),
    })
}

/// What a walk has found so far. Each of its threads adds to a list of its
/// own, which can be taken while that thread hangs on a dead disk.
#[derive(Default)]
struct Found {
    lists: Mutex<Vec<Arc<Mutex<Vec<File>>>>>,
    /// Links, looked into after the walk: each into a dead mount would hold
    /// one of its threads.
    links: Mutex<Vec<PathBuf>>,
    count: AtomicUsize,
    /// A limit cut the walk short.
    truncated: AtomicBool,
}

impl Found {
    fn is_empty(&self) -> bool {
        self.count.load(Ordering::Relaxed) == 0
    }
    fn list(&self) -> Arc<Mutex<Vec<File>>> {
        let list = Arc::default();
        self.lists.lock().unwrap().push(Arc::clone(&list));
        list
    }
    fn take(&self) -> Vec<File> {
        let lists = std::mem::take(&mut *self.lists.lock().unwrap());
        let mut files = Vec::new();
        for list in lists {
            files.append(&mut list.lock().unwrap());
        }
        files
    }
}

/// Find every file under `folder` that is not ignored. Links to folders are
/// not followed.
fn walk(
    folder: &Path,
    in_repository: bool,
    max_files: usize,
    time: Duration,
    stop: &AtomicBool,
    found: &Found,
) {
    let deadline = Instant::now() + time;
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
    let mut builder = WalkBuilder::new(folder);
    builder
        .threads(threads)
        // `.github` and `.env.example` are files like any other.
        .hidden(false)
        // Only what Git ignores: `.ignore` is ripgrep's own.
        .ignore(false)
        // In a repository, the rules above `folder` count, up to its top;
        // elsewhere a `.gitignore` counts on its own.
        .parents(in_repository)
        .require_git(in_repository)
        .filter_entry(move |entry| {
            let Some(name) = entry.file_name().to_str().filter(|_| entry.depth() > 0) else {
                return true;
            };
            !HIDDEN.contains(&name) && (in_repository || !GENERATED.contains(&name))
        });
    // Whether there is room for more.
    let add = |folder: &Path, path: &Path, modified, own: &Mutex<Vec<File>>| {
        let Some(path) = path.strip_prefix(folder).ok().and_then(relative) else {
            return true;
        };
        if found.count.fetch_add(1, Ordering::Relaxed) >= max_files {
            found.truncated.store(true, Ordering::Relaxed);
            return false;
        }
        own.lock().unwrap().push(File::new(path, modified));
        true
    };
    let add = &add;
    builder.build_parallel().run(|| {
        let own = found.list();
        let truncated = &found.truncated;
        Box::new(move |entry| {
            if stop.load(Ordering::Relaxed) {
                return WalkState::Quit;
            }
            if Instant::now() > deadline {
                truncated.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
            let Ok(entry) = entry else {
                return WalkState::Continue;
            };
            let Some(kind) = entry.file_type() else {
                return WalkState::Continue;
            };
            if kind.is_symlink() {
                let mut links = found.links.lock().unwrap();
                if links.len() < max_files {
                    links.push(entry.into_path());
                } else {
                    truncated.store(true, Ordering::Relaxed);
                }
                return WalkState::Continue;
            }
            if !kind.is_file() {
                return WalkState::Continue;
            }
            let Some(modified) = entry.metadata().ok().and_then(|data| file_time(&data)) else {
                return WalkState::Continue;
            };
            if add(folder, entry.path(), modified, &own) {
                WalkState::Continue
            } else {
                WalkState::Quit
            }
        })
    });
    let own = found.list();
    let links = std::mem::take(&mut *found.links.lock().unwrap());
    for link in links {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if Instant::now() > deadline {
            found.truncated.store(true, Ordering::Relaxed);
            return;
        }
        let modified = std::fs::metadata(&link).ok();
        if let Some(modified) = modified.and_then(|data| file_time(&data))
            && !add(folder, &link, modified, &own)
        {
            return;
        }
    }
}

/// When a regular file last changed; `None` for anything else.
fn file_time(metadata: &std::fs::Metadata) -> Option<u32> {
    metadata.is_file().then(|| {
        metadata
            .modified()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |at| at.as_secs().min(u32::MAX as u64) as u32)
    })
}

/// `path` with `/` between its parts. `None` for a name that is no text, or
/// holds a line break: neither could be written into a message.
fn relative(path: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = path
        .components()
        .map(|part| part.as_os_str().to_str())
        .collect();
    let path = parts?.join("/");
    (!path.is_empty() && !path.contains(char::is_control)).then_some(path)
}

/// Files Git tracks although a rule ignores them (added with `--force`): the
/// walk leaves them out, Git does not. Best effort, and quick: only the index
/// is read.
async fn tracked_though_ignored(folder: &Path) -> Vec<String> {
    let mut command = tokio::process::Command::new("git");
    command.current_dir(folder);
    for pair in super::files::GIT_NO_EXEC {
        command.args(["-c", pair]);
    }
    command.args([
        "-c",
        "core.quotePath=false",
        "ls-files",
        "--cached",
        "--ignored",
        "--exclude-standard",
        "-z",
    ]);
    let Ok(output) = owned_process::capture_limits(
        &mut command,
        4 * 1024 * 1024,
        64 * 1024,
        Duration::from_secs(3),
    )
    .await
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|path| relative(Path::new(std::str::from_utf8(path).ok()?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn walked(root: &Path, in_repository: bool, max: usize, time: Duration) -> (Vec<String>, bool) {
        let stop = AtomicBool::new(false);
        let found = Found::default();
        super::walk(root, in_repository, max, time, &stop, &found);
        let truncated = found.truncated.load(Ordering::Relaxed);
        let mut paths: Vec<_> = found
            .take()
            .into_iter()
            .map(|f| f.path.to_string())
            .collect();
        paths.sort();
        (paths, truncated)
    }

    #[test]
    fn a_walk_stops_at_its_limits_and_says_so() {
        let root = tempfile::tempdir().unwrap();
        for n in 0..40 {
            write(root.path(), &format!("d{}/{n}.txt", n % 4), "");
        }
        let time = Duration::from_secs(60);
        let (paths, truncated) = walked(root.path(), false, 10, time);
        assert_eq!((paths.len(), truncated), (10, true));
        let (paths, truncated) = walked(root.path(), false, 40, time);
        assert_eq!((paths.len(), truncated), (40, false));
        let (_, truncated) = walked(root.path(), false, 40, Duration::ZERO);
        assert!(truncated, "out of time");
    }

    #[test]
    fn outside_a_repository_ignore_files_still_count_and_dependencies_stay_out() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), ".gitignore", "*.log\n");
        write(root.path(), "a.log", "");
        write(root.path(), "a.txt", "");
        write(root.path(), "web/node_modules/x/index.js", "");
        let (paths, _) = walked(root.path(), false, 100, Duration::from_secs(60));
        assert_eq!(paths, [".gitignore", "a.txt"]);
    }

    /// Lists are shared, go stale and are made again: a new file is found on
    /// the next question, and a deleted one is never offered.
    #[tokio::test]
    async fn new_files_are_found_and_deleted_ones_are_not_offered() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "old.txt", "");
        let finder = Finder::default();
        let ask = async |query: &str| {
            let reply = finder
                .find(json!({"cwd": root.path(), "query": query}))
                .await
                .unwrap();
            reply["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["path"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(ask("txt").await, ["old.txt"]);
        write(root.path(), "new.txt", "");
        std::fs::remove_file(root.path().join("old.txt")).unwrap();
        assert!(ask("old").await.is_empty());
        // Age the list instead of waiting for it.
        let folder = paths::canonicalize(root.path()).unwrap();
        let held = finder.root(&folder);
        held.listing.send_modify(|listing| {
            let files = std::mem::take(&mut Arc::get_mut(listing.as_mut().unwrap()).unwrap().files);
            *listing = Some(Arc::new(Listing {
                files,
                truncated: false,
                made: Instant::now() - Duration::from_secs(3),
                took: Duration::ZERO,
            }));
        });
        assert_eq!(ask("new").await, ["new.txt"]);
    }

    /// A walk whose disk never answers gives back its turn and its folder,
    /// and starts no second thread there; other folders are still found.
    #[tokio::test]
    async fn a_stuck_walk_does_not_hold_up_other_folders() {
        let finder = Finder::default();
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let wait = Arc::new(Mutex::new(wait));
        let mut stuck = Vec::new();
        for path in ["/dead/a", "/dead/b"] {
            let root = finder.root(Path::new(path));
            let (thread, wait) = (root.thread.clone(), wait.clone());
            root.walking.store(true, Ordering::Release);
            let list = async move {
                let blocked = tokio::task::spawn_blocking(move || {
                    let _thread = thread;
                    let _ = wait.lock().unwrap().recv();
                });
                blocked.await.ok()?;
                None
            };
            finder.keep(Path::new(path), &root, list, Duration::from_millis(50));
            stuck.push(root);
        }
        let folder = tempfile::tempdir().unwrap();
        write(folder.path(), "a.txt", "");
        let reply = finder.find(json!({"cwd": folder.path()})).await.unwrap();
        assert_eq!(reply["files"][0]["path"], "a.txt");
        assert_eq!(finder.shared.walks.available_permits(), 2);
        for root in &stuck {
            assert!(!root.walking.load(Ordering::Acquire));
            assert!(root.stuck());
            let error = finder.listing(Path::new("/dead"), root).await.err();
            assert!(error.unwrap().to_string().contains("does not answer"));
            assert!(!root.walking.load(Ordering::Acquire), "not walked again");
        }
        drop(release);
        for root in &stuck {
            while root.stuck() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    /// One folder inside that does not answer (here its `.gitignore` is a pipe
    /// nobody writes to) does not hide the rest, and typing on does not wait
    /// for it again.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dead_place_inside_a_folder_does_not_hide_the_rest() {
        let folder = tempfile::tempdir().unwrap();
        for n in 0..30 {
            write(folder.path(), &format!("d{}/{n}.txt", n % 3), "");
        }
        write(folder.path(), "dead/in.txt", "");
        let pipe = folder.path().join("dead/.gitignore");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        let mut finder = Finder::default();
        finder.times = (Duration::from_millis(400), Duration::from_millis(400));
        let ask = |query: &str| finder.find(json!({"cwd": folder.path(), "query": query}));
        let reply = ask("txt").await.unwrap();
        assert_eq!(reply["files"].as_array().unwrap().len(), 30);
        assert_eq!(reply["truncated"], true);

        let root = finder.root(&paths::canonicalize(folder.path()).unwrap());
        assert!(root.stuck());
        *root.used.lock().unwrap() = Instant::now() - KEEP * 2;
        forget_unused(&mut finder.shared.roots.lock().unwrap());
        assert!(!finder.shared.roots.lock().unwrap().is_empty());
        root.listing.send_modify(|listing| {
            let held = Arc::get_mut(listing.as_mut().unwrap()).unwrap();
            held.made = Instant::now() - Duration::from_secs(60);
        });
        let asked = Instant::now();
        let reply = ask("nowhere").await.unwrap();
        assert!(reply["files"].as_array().unwrap().is_empty());
        assert!(asked.elapsed() < GRACE, "{:?}", asked.elapsed());

        // Someone writes: the walk ends, and the folder is walked anew.
        std::fs::write(&pipe, "").unwrap();
        while root.stuck() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// A path whose lookup has hung is refused at once instead of taking a
    /// thread for every key typed.
    #[tokio::test]
    async fn a_folder_that_does_not_answer_is_not_asked_again() {
        let finder = Finder::default();
        let folder = tempfile::tempdir().unwrap();
        let lookups = &finder.shared.lookups;
        let hung = Instant::now() - PATIENCE - Duration::from_secs(1);
        lookups.lock().unwrap().insert(folder.path().into(), hung);
        let ask = || finder.find(json!({"cwd": folder.path()}));
        assert!(ask().await.unwrap_err().to_string().contains("not answer"));
        lookups.lock().unwrap().clear();
        assert!(ask().await.is_ok());
        assert!(lookups.lock().unwrap().is_empty());
    }

    #[test]
    fn the_folders_longest_unused_make_room() {
        let mut roots = HashMap::new();
        for (path, files, ago) in [("/a", 40, 3), ("/b", 40, 2), ("/c", 40, 1), ("/new", 90, 9)] {
            let files = (0..files).map(|n| File::new(n.to_string(), 0)).collect();
            let listing = Listing {
                files,
                truncated: false,
                made: Instant::now(),
                took: Duration::ZERO,
            };
            let root = Root {
                listing: watch::Sender::new(Some(Arc::new(listing))),
                walking: AtomicBool::new(false),
                used: Mutex::new(Instant::now() - Duration::from_secs(ago)),
                thread: Default::default(),
            };
            roots.insert(PathBuf::from(path), Arc::new(root));
        }
        forget_beyond(&mut roots, Path::new("/new"), 130);
        let mut left: Vec<_> = roots.keys().map(|p| p.to_str().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["/c", "/new"]);
        forget_beyond(&mut roots, Path::new("/new"), 10);
        assert_eq!(roots.len(), 1, "the folder asked about stays");
    }

    /// How long a large repository takes; run with `--ignored --nocapture`
    /// and `WKS_FIND_IN` naming one.
    #[tokio::test]
    #[ignore = "a measurement, not a check"]
    async fn timings() {
        let root = std::env::var("WKS_FIND_IN").unwrap();
        let finder = Finder::default();
        for query in ["", "main", "m", "src/mod", "zzqx", "drv usb core"] {
            let at = Instant::now();
            let reply = finder
                .find(json!({"cwd": root, "query": query, "limit": 8}))
                .await
                .unwrap();
            println!("{query:?}: {:?}\n  {}", at.elapsed(), reply);
        }
    }
}
