//! Sidebar sessions claudemon has evicted from memory.
//!
//! The roster lists every id in the shared sidebar set (`sessionOpen`), but
//! the projection only holds the rows claudemon keeps in memory: stopped
//! sessions idle past seven days are evicted. Those are still answerable
//! from claudemon's permanent history (`GET /sessions/{id}`), so this cache
//! reads each missing sidebar id once and lists it as a stopped row. A
//! sidebar session therefore never vanishes because the engine let its
//! in-memory row go. A 404 means the id is genuinely unknown: not listed.
//!
//! The engine's default list also leaves out stopped sessions it has proven
//! were never used, which the sidebar still shows (as Ended). An older
//! engine left out every session without Claude's hooks, used or not. So a
//! sidebar can be made wholly of rows from here, and the first fill is part
//! of startup: a roster read waits for it ([`Evicted::wait_filled`], never
//! past [`FIRST_FILL_WAIT`]; it is over at once when none is missing), and rows
//! found after a read was already answered are announced
//! ([`Evicted::answered`]).
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::{
        RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{sync::watch, time::Instant};

/// Reads per pass, so a large migrated sidebar fills over a few passes
/// instead of one burst.
pub(super) const MAX_READS_PER_PASS: usize = 64;
/// Concurrent reads within a pass.
pub(super) const CONCURRENCY: usize = 8;
/// The longest a roster read waits for the first fill, counted from when the
/// session service was made: a slow or hung engine delays the list by this
/// much once, and what it answers later is announced.
pub(super) const FIRST_FILL_WAIT: Duration = Duration::from_secs(2);

pub(super) struct Evicted {
    /// `Some(row)` lists the id; `None` remembers a 404 until the sidebar
    /// changes.
    rows: RwLock<BTreeMap<String, Option<Value>>>,
    /// Sidebar version the negative entries were learned at.
    version: RwLock<Option<i64>>,
    /// Whether the first fill is over.
    filled: watch::Sender<bool>,
    /// When a roster read stops waiting for it.
    wait_until: Instant,
    /// A roster read was answered: a client holds a list that lacks whatever
    /// a later pass finds.
    answered: AtomicBool,
}

impl Default for Evicted {
    fn default() -> Self {
        Self::waiting(FIRST_FILL_WAIT)
    }
}

/// What one fill pass reads, and which cached ids it drops.
pub(super) fn plan(
    open: &BTreeSet<String>,
    resident: &BTreeSet<String>,
    cached: &BTreeMap<String, Option<Value>>,
) -> (Vec<String>, Vec<String>) {
    let read = open
        .iter()
        .filter(|id| !resident.contains(*id) && !cached.contains_key(*id))
        .take(MAX_READS_PER_PASS)
        .cloned()
        .collect();
    let drop = cached
        .keys()
        .filter(|id| !open.contains(*id) || resident.contains(*id))
        .cloned()
        .collect();
    (read, drop)
}

/// A definitive "no such session" from the engine.
pub(super) fn is_not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<claudemon::daemon::embedded::CommandRejected>()
        .is_some_and(|rejected| rejected.status == 404)
}

impl Evicted {
    pub(super) fn waiting(first_fill: Duration) -> Self {
        Self {
            rows: Default::default(),
            version: Default::default(),
            filled: watch::channel(false).0,
            wait_until: Instant::now() + first_fill,
            answered: AtomicBool::new(false),
        }
    }

    /// The first fill is over, whatever it could read.
    pub(super) fn set_filled(&self) {
        self.filled.send_replace(true);
    }

    /// Wait for the first fill, but never past [`FIRST_FILL_WAIT`].
    pub(super) async fn wait_filled(&self) {
        let mut filled = self.filled.subscribe();
        let _ = tokio::time::timeout_at(self.wait_until, filled.wait_for(|done| *done)).await;
    }

    /// A roster read is about to be answered. Called before it reads the
    /// rows, so a pass landing meanwhile is in the answer or announced.
    pub(super) fn set_answered(&self) {
        self.answered.store(true, Ordering::SeqCst);
    }

    /// Whether some client may hold a list from before now.
    pub(super) fn answered(&self) -> bool {
        self.answered.load(Ordering::SeqCst)
    }

    /// Cached rows for ids still missing from the projection.
    pub(super) fn listed(&self, resident: &BTreeSet<String>) -> Vec<Value> {
        self.rows
            .read()
            .unwrap()
            .iter()
            .filter(|(id, _)| !resident.contains(*id))
            .filter_map(|(_, row)| row.clone())
            .collect()
    }

    /// The cached row of one id.
    pub(super) fn row(&self, id: &str) -> Option<Value> {
        self.rows.read().unwrap().get(id).cloned().flatten()
    }

    /// One pass: forget a 404 learned under an older sidebar, drop ids that
    /// left the sidebar or came back into memory, then read missing ones.
    /// Transport errors are retried on the next pass. Returns the rows this
    /// pass read.
    pub(super) async fn fill<F, Fut>(
        &self,
        version: i64,
        open: &BTreeSet<String>,
        resident: &BTreeSet<String>,
        read: F,
    ) -> Vec<Value>
    where
        F: Fn(String) -> Fut,
        Fut: Future<Output = anyhow::Result<Value>>,
    {
        use futures_util::StreamExt;
        {
            let mut learned = self.version.write().unwrap();
            if *learned != Some(version) {
                self.rows.write().unwrap().retain(|_, row| row.is_some());
                *learned = Some(version);
            }
        }
        let (reads, drop) = plan(open, resident, &self.rows.read().unwrap());
        if !drop.is_empty() {
            let mut rows = self.rows.write().unwrap();
            for id in &drop {
                rows.remove(id);
            }
        }
        if reads.is_empty() {
            return Vec::new();
        }
        let results: Vec<(String, anyhow::Result<Value>)> = futures_util::stream::iter(reads)
            .map(|id| {
                let pending = read(id.clone());
                async move { (id, pending.await) }
            })
            .buffer_unordered(CONCURRENCY)
            .collect()
            .await;
        let mut rows = self.rows.write().unwrap();
        let mut read_now = Vec::new();
        for (id, result) in results {
            match result {
                Ok(row) if row["session_id"].as_str() == Some(id.as_str()) => {
                    let row = super::snapshots::compat(row);
                    read_now.push(row.clone());
                    rows.insert(id, Some(row));
                }
                Ok(_) => {}
                Err(error) if is_not_found(&error) => {
                    rows.insert(id, None);
                }
                Err(error) => {
                    eprintln!("sidebar session {id} could not be read from history: {error}")
                }
            }
        }
        read_now
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ids(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|id| (*id).to_owned()).collect()
    }

    fn not_found() -> anyhow::Error {
        claudemon::daemon::embedded::CommandRejected {
            status: 404,
            message: "daemon returned 404 Not Found: session not found".into(),
        }
        .into()
    }

    #[test]
    fn plan_reads_missing_sidebar_ids_and_drops_stale_cache() {
        let cached = BTreeMap::from([
            ("gone".to_owned(), Some(json!({}))),
            ("back".to_owned(), Some(json!({}))),
            ("kept".to_owned(), None),
        ]);
        let (read, drop) = plan(
            &ids(&["live", "old", "back", "kept"]),
            &ids(&["live", "back"]),
            &cached,
        );
        assert_eq!(read, vec!["old".to_owned()]);
        assert_eq!(drop, vec!["back".to_owned(), "gone".to_owned()]);
    }

    #[tokio::test]
    async fn evicted_sidebar_ids_list_from_history_and_404s_are_not_listed() {
        let evicted = Evicted::default();
        let open = ids(&["old", "unknown", "flaky", "resident"]);
        let resident = ids(&["resident"]);
        evicted
            .fill(1, &open, &resident, |id| async move {
                match id.as_str() {
                    "old" => Ok(json!({"session_id":"old","mode":"stopped","history":true})),
                    "unknown" => Err(not_found()),
                    _ => Err(anyhow::anyhow!("engine busy")),
                }
            })
            .await;
        let listed = evicted.listed(&resident);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["sessionId"], "old");
        assert_eq!(listed[0]["mode"], "stopped");
        // A 404 is remembered (no re-read) under the same sidebar version;
        // a transport error is retried.
        let reads = std::sync::Mutex::new(Vec::new());
        evicted
            .fill(1, &open, &resident, |id| {
                reads.lock().unwrap().push(id.clone());
                async move { Err::<Value, _>(anyhow::anyhow!("still busy")) }
            })
            .await;
        assert_eq!(*reads.lock().unwrap(), vec!["flaky".to_owned()]);
        // A sidebar change re-asks about the 404.
        reads.lock().unwrap().clear();
        evicted
            .fill(2, &open, &resident, |id| {
                reads.lock().unwrap().push(id.clone());
                async move { Err::<Value, _>(not_found()) }
            })
            .await;
        assert_eq!(
            *reads.lock().unwrap(),
            vec!["flaky".to_owned(), "unknown".to_owned()]
        );
        // Back in memory, or off the sidebar: no longer served from here.
        evicted
            .fill(2, &ids(&["old"]), &ids(&["old"]), |_| async {
                Ok::<Value, anyhow::Error>(json!({}))
            })
            .await;
        assert!(evicted.listed(&BTreeSet::new()).is_empty());
    }
}
