//! Tearing down a hub's runtime, and what a slow teardown means for the next
//! hub.
//!
//! Aborting a task never stops the blocking work it started, so that work can
//! outlive the shutdown limit. Until it ends it may still write the hub's
//! files, so a hub over the same files is refused; a hub over other files
//! shares nothing with it and starts normally. The refusal ends with the work.
use super::Options;
use crate::services::{platform::paths, workspace::memory_db::MemoryDb};
use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

/// How long a hub's shutdown waits for blocking work it no longer needs.
pub(super) const LIMIT: Duration = Duration::from_secs(2);

/// Teardowns in progress, in every hub of this process.
static TEARDOWNS: Mutex<Vec<Teardown>> = Mutex::new(Vec::new());

struct Teardown {
    id: u64,
    state: StatePaths,
    /// It passed the limit: its hub reported a failed shutdown and is gone.
    overdue: bool,
}

fn teardowns() -> MutexGuard<'static, Vec<Teardown>> {
    TEARDOWNS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The files and directories a hub keeps its state in.
#[derive(Clone)]
pub(super) struct StatePaths(Vec<PathBuf>);

impl StatePaths {
    pub(super) fn of(options: &Options) -> Self {
        Self(
            [
                &options.claude_hook_settings,
                &options.scoped_tokens,
                &options.data_dir,
                &options.config_dir,
                &options.home_dir,
                &options.jobs_file,
                &options.work_queue_file,
                &options.peers_file,
                &options.plugins_dir,
                &options.trusted_hosts_file,
                &options.push_dir,
                &options.nodes_file,
            ]
            .into_iter()
            .flatten()
            .filter(|path| !path.as_os_str().is_empty())
            .map(|path| resolved(path))
            .collect(),
        )
    }
    /// Whether one hub's state is, or lies inside, the other's.
    fn overlaps(&self, other: &Self) -> bool {
        self.0.iter().any(|a| {
            other
                .0
                .iter()
                .any(|b| paths::contained(a, b) || paths::contained(b, a))
        })
    }
}

/// One spelling per location, whether or not it exists yet.
fn resolved(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    paths::canonicalize(&absolute).unwrap_or(absolute)
}

/// Fails while an earlier hub's leftover work may still write `state`.
pub(super) fn ensure_released(state: &StatePaths) -> anyhow::Result<()> {
    anyhow::ensure!(
        !teardowns()
            .iter()
            .any(|teardown| teardown.overdue && teardown.state.overlaps(state)),
        "a previous hub over the same files is still finishing blocking work after its shutdown; try again once it has ended"
    );
    Ok(())
}

/// Shuts `runtime` down, waiting at most `limit` for its blocking work. False
/// means some was still running; it is then watched until it ends, and
/// [`ensure_released`] refuses `state` for as long.
pub(super) fn shut_down(
    runtime: tokio::runtime::Runtime,
    state: StatePaths,
    limit: Duration,
) -> bool {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let paths = state.clone();
    teardowns().push(Teardown {
        id,
        state,
        overdue: false,
    });
    let (ended, wait) = mpsc::channel();
    let teardown = move || {
        // Unlike `shutdown_timeout`, dropping a runtime returns only once
        // every blocking thread has finished.
        drop(runtime);
        for path in &paths.0 {
            MemoryDb::close(path);
        }
        teardowns().retain(|teardown| teardown.id != id);
        let _ = ended.send(());
    };
    // A thread that cannot start drops the closure, and with it the runtime,
    // here: the same wait, without the limit.
    if std::thread::Builder::new()
        .name("hub-teardown".into())
        .spawn(teardown)
        .is_err()
    {
        teardowns().retain(|teardown| teardown.id != id);
        return true;
    }
    if wait.recv_timeout(limit).is_ok() {
        return true;
    }
    // It may have ended just now; then its entry is gone and nothing is left.
    match teardowns().iter_mut().find(|teardown| teardown.id == id) {
        Some(teardown) => {
            teardown.overdue = true;
            false
        }
        None => true,
    }
}
