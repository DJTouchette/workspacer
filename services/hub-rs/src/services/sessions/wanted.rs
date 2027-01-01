//! The sessions that somebody still wants, which are not to expire whatever
//! their age (`super::retention`): open, waiting, with something unsent, or
//! taking part in something that is not over.
//!
//! As with [`super::forget`], each context registers what it knows, so
//! nothing here names their stores. A store that cannot be read means that
//! nothing expires: what it would have said is not known. None of this keeps
//! the user from deleting a session from History.
use anyhow::{Context as _, Result, bail};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// May read files: it runs off the async runtime.
type Source = Arc<dyn Fn() -> Result<BTreeSet<String>> + Send + Sync>;
/// Each child session's parent.
type Parents = Arc<dyn Fn() -> BTreeMap<String, String> + Send + Sync>;

#[derive(Clone)]
struct Registered {
    /// Names the store, for the message when it cannot be read.
    what: &'static str,
    source: Source,
    /// It names roots: what they started is wanted with them.
    below: bool,
}

#[derive(Default)]
struct State {
    sources: Vec<Registered>,
    parents: Vec<Parents>,
}

/// The registered sources, shared by every clone.
#[derive(Clone, Default)]
pub(crate) struct Wanted {
    state: Arc<Mutex<State>>,
    pub(crate) holds: Holds,
}

#[derive(Default)]
struct Held {
    /// What is worked with right now, and how many times.
    held: BTreeMap<String, usize>,
    /// The one being deleted for its age.
    leaving: BTreeSet<String>,
}

/// The sessions worked with right now. Apart from the sources, which hold the
/// services that take this one.
#[derive(Clone, Default)]
pub(crate) struct Holds(Arc<Mutex<Held>>);

/// Sessions something works with, until it is dropped.
pub(crate) struct Hold {
    holds: Holds,
    ids: Vec<String>,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut state = self.holds.0.lock().unwrap();
        for id in &self.ids {
            if let Some(count) = state.held.get_mut(id) {
                *count -= 1;
                if *count == 0 {
                    state.held.remove(id);
                }
            }
        }
    }
}

/// A session that is being deleted for its age, until it is dropped.
pub(super) struct Leaving {
    holds: Holds,
    id: String,
}

impl Drop for Leaving {
    fn drop(&mut self) {
        self.holds.0.lock().unwrap().leaving.remove(&self.id);
    }
}

impl Holds {
    /// Keep `ids` from expiring while something works with them. Refused for
    /// one that is being deleted this moment.
    pub(crate) fn hold(&self, ids: &[&str]) -> Result<Hold> {
        let mut state = self.0.lock().unwrap();
        let ids: Vec<String> = ids
            .iter()
            .filter(|id| !id.is_empty())
            .map(|id| id.to_string())
            .collect();
        if let Some(id) = ids.iter().find(|id| state.leaving.contains(*id)) {
            bail!("session {id} is being deleted: it was kept for as long as the settings say");
        }
        for id in &ids {
            *state.held.entry(id.clone()).or_default() += 1;
        }
        Ok(Hold {
            holds: self.clone(),
            ids,
        })
    }

    /// Delete `id` for its age, unless something works with it. To be held
    /// from before it is asked whether it is wanted until it is gone.
    pub(super) fn leave(&self, id: &str) -> Option<Leaving> {
        let mut state = self.0.lock().unwrap();
        if state.held.contains_key(id) || !state.leaving.insert(id.to_owned()) {
            return None;
        }
        Some(Leaving {
            holds: self.clone(),
            id: id.to_owned(),
        })
    }
}

impl Wanted {
    fn register(
        &self,
        what: &'static str,
        below: bool,
        source: impl Fn() -> Result<BTreeSet<String>> + Send + Sync + 'static,
    ) {
        self.state.lock().unwrap().sources.push(Registered {
            what,
            source: Arc::new(source),
            below,
        });
    }

    /// `what` names the store whose sessions `source` gives.
    pub(crate) fn add(
        &self,
        what: &'static str,
        source: impl Fn() -> Result<BTreeSet<String>> + Send + Sync + 'static,
    ) {
        self.register(what, false, source);
    }

    /// As [`Self::add`], for sessions whose every descendant is wanted too.
    pub(crate) fn add_lineages(
        &self,
        what: &'static str,
        source: impl Fn() -> Result<BTreeSet<String>> + Send + Sync + 'static,
    ) {
        self.register(what, true, source);
    }

    /// Who started whom, or came before whom, as one store knows it.
    pub(crate) fn add_parents(
        &self,
        parents: impl Fn() -> BTreeMap<String, String> + Send + Sync + 'static,
    ) {
        self.state.lock().unwrap().parents.push(Arc::new(parents));
    }

    /// A store that starts empty when `path` cannot be read: then nobody
    /// knows what it held until the hub starts again. To be called before the
    /// store writes the file.
    pub(crate) fn add_file(&self, what: &'static str, path: PathBuf) {
        let problem = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<serde::de::IgnoredAny>(&bytes)
                .err()
                .map(|error| error.to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => Some(error.to_string()),
        };
        if let Some(problem) = problem {
            self.add(what, move || bail!("{problem}"));
        }
    }

    /// All of them: what the sources name, whoever they were started by, and
    /// what was started below the roots among them.
    pub(super) async fn all(&self) -> Result<HashSet<String>> {
        let (sources, parents) = {
            let state = self.state.lock().unwrap();
            (state.sources.clone(), state.parents.clone())
        };
        let held = self.holds.0.lock().unwrap().held.clone();
        tokio::task::spawn_blocking(move || {
            let mut wanted: HashSet<String> = held.into_keys().collect();
            let mut roots = BTreeSet::new();
            for Registered {
                what,
                source,
                below,
            } in sources
            {
                let named = source().with_context(|| format!("{what} cannot be read"))?;
                if below {
                    roots.extend(named);
                } else {
                    wanted.extend(named);
                }
            }
            let parents = parents.iter().map(|parents| parents()).collect::<Vec<_>>();
            lineage(&mut wanted, roots, &parents);
            Ok(wanted)
        })
        .await?
    }
}

fn lineage(
    wanted: &mut HashSet<String>,
    roots: BTreeSet<String>,
    parents: &[BTreeMap<String, String>],
) {
    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut above: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (child, parent) in parents.iter().flatten() {
        children.entry(parent).or_default().push(child);
        above.entry(child).or_default().push(parent);
    }
    let reach = |from: Vec<String>, next: &BTreeMap<&str, Vec<&str>>| {
        let mut seen: BTreeSet<String> = from.iter().cloned().collect();
        let mut open = from;
        while let Some(id) = open.pop() {
            for id in next.get(id.as_str()).into_iter().flatten() {
                if seen.insert((*id).to_owned()) {
                    open.push((*id).to_owned());
                }
            }
        }
        seen
    };
    wanted.extend(reach(roots.into_iter().collect(), &children));
    wanted.extend(reach(wanted.iter().cloned().collect(), &above));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn ids(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[tokio::test]
    async fn a_pinned_session_keeps_what_it_started_and_a_worker_keeps_who_started_it() {
        let wanted = Wanted::default();
        // Registered on a clone, as every context does.
        let shared = wanted.clone();
        shared.add_lineages("the pinned sessions", || Ok(ids(&["pinned"])));
        shared.add("the queued messages", || Ok(ids(&["worker"])));
        shared.add_parents(|| {
            [
                ("below", "pinned"),
                ("deeper", "below"),
                ("worker", "manager"),
                ("old", "manager"),
                // A record gone wrong does not hang it.
                ("loop", "loop"),
            ]
            .map(|(child, parent)| (child.into(), parent.into()))
            .into()
        });
        let all = wanted.all().await.unwrap();
        let all: BTreeSet<String> = all.into_iter().collect();
        assert_eq!(
            all,
            ids(&["below", "deeper", "manager", "pinned", "worker"])
        );
    }

    #[tokio::test]
    async fn one_store_that_cannot_be_read_stops_it_all() {
        let wanted = Wanted::default();
        let broken = Arc::new(AtomicBool::new(true));
        let source = broken.clone();
        wanted.add("the tasks", move || match source.load(Ordering::SeqCst) {
            true => bail!("disk full"),
            false => Ok(ids(&["s1"])),
        });
        let error = wanted.all().await.unwrap_err();
        assert_eq!(format!("{error:#}"), "the tasks cannot be read: disk full");
        broken.store(false, Ordering::SeqCst);
        assert!(wanted.all().await.unwrap().contains("s1"));

        // A store that started empty from a broken file stays unknown, also
        // once it has written the file anew.
        let dir = tempfile::tempdir().unwrap();
        wanted.add_file("the sidebar", dir.path().join("none.json"));
        wanted.all().await.unwrap();
        let path = dir.path().join("session-open.json");
        std::fs::write(&path, "{\"open\":").unwrap();
        wanted.add_file("the sidebar", path.clone());
        std::fs::write(&path, "{}").unwrap();
        wanted.all().await.unwrap_err();
    }

    #[tokio::test]
    async fn what_is_worked_with_is_wanted_and_what_leaves_is_not_taken_up() {
        let wanted = Wanted::default();
        let first = wanted.holds.hold(&["s1", ""]).unwrap();
        let second = wanted.holds.hold(&["s1"]).unwrap();
        drop(first);
        assert!(wanted.holds.leave("s1").is_none());
        assert_eq!(wanted.all().await.unwrap().len(), 1);
        drop(second);
        assert!(wanted.all().await.unwrap().is_empty());
        let leaving = wanted.holds.leave("s1").unwrap();
        assert!(wanted.holds.hold(&["s2", "s1"]).is_err());
        // Refused as a whole.
        assert!(wanted.holds.leave("s2").is_some());
        drop(leaving);
        wanted.holds.hold(&["s1"]).unwrap();
    }
}
