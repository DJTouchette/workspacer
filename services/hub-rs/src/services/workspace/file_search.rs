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
use tokio::sync::{Semaphore, watch};
use workspacer_kernel::methods;

/// Files kept per folder, and how long one walk may take: longer in a
/// repository, which a disk not read lately can need, than in a folder that
/// may be a whole home directory.
const MAX_FILES: usize = 400_000;
const REPOSITORY_TIME: Duration = Duration::from_secs(8);
const FOLDER_TIME: Duration = Duration::from_secs(4);
/// How long a first answer may take: a walk, after one for another folder.
const PATIENCE: Duration = Duration::from_secs(9);
/// A list this young is used as it is; one that took long to make is used
/// longer, so typing in a huge folder never keeps it walking.
const FRESH: Duration = Duration::from_secs(2);
const FRESH_WALKS: u32 = 10;
/// How long an answer waits for a newer list before using the one at hand.
const GRACE: Duration = Duration::from_millis(300);
/// Lists unused for this long are dropped.
const KEEP: Duration = Duration::from_secs(5 * 60);
const MAX_ROOTS: usize = 16;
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
}

struct Shared {
    roots: Mutex<HashMap<PathBuf, Arc<Root>>>,
    /// Two folders walk at a time.
    walks: Semaphore,
}

pub struct Finder {
    shared: Arc<Shared>,
    /// Ends a walk still running when the hub goes.
    stop: Arc<AtomicBool>,
}

impl Default for Finder {
    fn default() -> Self {
        Self {
            shared: Arc::new(Shared {
                roots: Default::default(),
                walks: Semaphore::new(2),
            }),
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
        let cwd = PathBuf::from(text("cwd")?);
        let folder = tokio::task::spawn_blocking(move || {
            let folder = paths::canonicalize(&cwd)?;
            if !folder.is_dir() {
                bail!("{} is not a folder", folder.display());
            }
            Ok(folder)
        })
        .await??;

        let root = self.root(&folder);
        let listing = self.listing(&folder, &root).await?;
        let mut reply = answer(&folder, listing.clone(), query.clone(), limit).await?;
        // Maybe the file is newer than the list.
        if reply["files"].as_array().is_some_and(Vec::is_empty)
            && !query.trim().is_empty()
            && listing.stale(2)
        {
            self.walk(&folder, &root);
            let newer = self.wait(&root, Some(&listing), PATIENCE).await;
            if let Some(newer) = newer {
                reply = answer(&folder, newer, query, limit).await?;
            }
        }
        Ok(reply)
    }

    fn root(&self, folder: &Path) -> Arc<Root> {
        let mut roots = self.shared.roots.lock().unwrap();
        forget_unused(&mut roots);
        if !roots.contains_key(folder) && roots.len() >= MAX_ROOTS {
            let oldest = roots
                .iter()
                .min_by_key(|(_, root)| *root.used.lock().unwrap())
                .map(|(path, _)| path.clone());
            oldest.and_then(|path| roots.remove(&path));
        }
        let root = roots.entry(folder.to_owned()).or_insert_with(|| {
            Arc::new(Root {
                listing: watch::Sender::new(None),
                walking: AtomicBool::new(false),
                used: Mutex::new(Instant::now()),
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
            Some(held) if !held.stale(FRESH_WALKS) => Ok(held),
            Some(held) => {
                self.walk(folder, root);
                Ok(self.wait(root, Some(&held), GRACE).await.unwrap_or(held))
            }
            None => {
                self.walk(folder, root);
                self.wait(root, None, PATIENCE)
                    .await
                    .ok_or_else(|| anyhow!("listing the files took too long; try again"))
            }
        }
    }

    /// A list other than `held`, within `time`.
    async fn wait(
        &self,
        root: &Root,
        held: Option<&Arc<Listing>>,
        time: Duration,
    ) -> Option<Arc<Listing>> {
        let mut listing = root.listing.subscribe();
        let newer = listing.wait_for(|now| match (now, held) {
            (Some(now), Some(held)) => !Arc::ptr_eq(now, held),
            (now, _) => now.is_some(),
        });
        tokio::time::timeout(time, newer).await.ok()?.ok()?.clone()
    }

    /// Walk `folder` unless a walk is on its way. It outlives the request:
    /// the next one uses what it found.
    fn walk(&self, folder: &Path, root: &Arc<Root>) {
        if root.walking.swap(true, Ordering::AcqRel) {
            return;
        }
        let (folder, root) = (folder.to_owned(), root.clone());
        let (shared, stop) = (self.shared.clone(), self.stop.clone());
        tokio::spawn(async move {
            let listing = match shared.walks.acquire().await {
                Ok(_permit) => list(folder, stop).await,
                Err(_) => None,
            };
            if let Some(listing) = listing {
                root.listing.send_replace(Some(Arc::new(listing)));
            }
            root.walking.store(false, Ordering::Release);
            drop(root);
            tokio::time::sleep(KEEP + Duration::from_secs(1)).await;
            forget_unused(&mut shared.roots.lock().unwrap());
        });
    }
}

fn forget_unused(roots: &mut HashMap<PathBuf, Arc<Root>>) {
    roots.retain(|_, root| root.used.lock().unwrap().elapsed() < KEEP);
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

async fn list(folder: PathBuf, stop: Arc<AtomicBool>) -> Option<Listing> {
    let started = Instant::now();
    let in_repository = {
        let folder = folder.clone();
        tokio::task::spawn_blocking(move || folder.ancestors().any(|dir| dir.join(".git").exists()))
            .await
            .ok()?
    };
    let walk = {
        let folder = folder.clone();
        tokio::task::spawn_blocking(move || {
            let time = if in_repository {
                REPOSITORY_TIME
            } else {
                FOLDER_TIME
            };
            let walked = walked(&folder, in_repository, MAX_FILES, time, &stop);
            // A folder its own repository ignores (dotfiles kept in the home
            // directory, say) is still what was asked about.
            if in_repository && walked.0.is_empty() {
                self::walked(&folder, false, MAX_FILES, FOLDER_TIME, &stop)
            } else {
                walked
            }
        })
    };
    let (walk, tracked) = tokio::join!(walk, async {
        if in_repository {
            tracked_though_ignored(&folder).await
        } else {
            Vec::new()
        }
    });
    let (mut files, truncated) = walk.ok()?;
    if !tracked.is_empty() {
        let extra = tokio::task::spawn_blocking(move || {
            tracked
                .into_iter()
                .filter_map(|path| {
                    let modified = file_time(&std::fs::metadata(folder.join(&path)).ok()?)?;
                    Some(File::new(path, modified))
                })
                .collect::<Vec<_>>()
        });
        files.extend(extra.await.unwrap_or_default());
    }
    files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    files.dedup_by(|a, b| a.path == b.path);
    Some(Listing {
        files,
        truncated,
        made: Instant::now(),
        took: started.elapsed(),
    })
}

/// Every file under `folder` that is not ignored, and whether a limit cut
/// the walk short. Links to folders are not followed.
fn walked(
    folder: &Path,
    in_repository: bool,
    max_files: usize,
    time: Duration,
    stop: &AtomicBool,
) -> (Vec<File>, bool) {
    let deadline = Instant::now() + time;
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(4));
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
    let count = AtomicUsize::new(0);
    let truncated = AtomicBool::new(false);
    let files = Mutex::new(Vec::new());
    builder.build_parallel().run(|| {
        // Each thread hands its files over when it ends.
        let mut own = Batch {
            files: Vec::new(),
            all: &files,
        };
        let (count, truncated) = (&count, &truncated);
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
            let Some(modified) = entry
                .file_type()
                .filter(|kind| kind.is_file() || kind.is_symlink())
                .and_then(|kind| {
                    let metadata = if kind.is_symlink() {
                        std::fs::metadata(entry.path()).ok()?
                    } else {
                        entry.metadata().ok()?
                    };
                    file_time(&metadata)
                })
            else {
                return WalkState::Continue;
            };
            let Some(path) = entry.path().strip_prefix(folder).ok().and_then(relative) else {
                return WalkState::Continue;
            };
            if count.fetch_add(1, Ordering::Relaxed) >= max_files {
                truncated.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
            own.files.push(File::new(path, modified));
            WalkState::Continue
        })
    });
    (files.into_inner().unwrap(), truncated.into_inner())
}

struct Batch<'a> {
    files: Vec<File>,
    all: &'a Mutex<Vec<File>>,
}

impl Drop for Batch<'_> {
    fn drop(&mut self) {
        if let Ok(mut all) = self.all.lock() {
            all.append(&mut self.files);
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

    fn walk(root: &Path, in_repository: bool, max: usize, time: Duration) -> (Vec<String>, bool) {
        let stop = AtomicBool::new(false);
        let (files, truncated) = walked(root, in_repository, max, time, &stop);
        let mut paths: Vec<_> = files.into_iter().map(|f| f.path.to_string()).collect();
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
        let (paths, truncated) = walk(root.path(), false, 10, time);
        assert_eq!((paths.len(), truncated), (10, true));
        let (paths, truncated) = walk(root.path(), false, 40, time);
        assert_eq!((paths.len(), truncated), (40, false));
        let (_, truncated) = walk(root.path(), false, 40, Duration::ZERO);
        assert!(truncated, "out of time");
    }

    #[test]
    fn outside_a_repository_ignore_files_still_count_and_dependencies_stay_out() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), ".gitignore", "*.log\n");
        write(root.path(), "a.log", "");
        write(root.path(), "a.txt", "");
        write(root.path(), "web/node_modules/x/index.js", "");
        let (paths, _) = walk(root.path(), false, 100, Duration::from_secs(60));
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
