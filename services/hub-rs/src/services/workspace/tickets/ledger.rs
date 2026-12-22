//! What this hub changed in the tracker, in `<config>/ticket-writes.json`:
//! the comments it posted, the moves it made and the tickets it created, so
//! a watch on a ticket does not report the user's own changes back as news
//! ([`Ledger::ours`]). It also remembers which submits were sent
//! ([`Ledger::begin`]), so the same one is never sent twice, not even after
//! a restart in the middle of it.
use super::write::Outcome;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Mutex, MutexGuard, PoisonError},
};

/// Records of each kind kept, newest last. A watch reads far more often than
/// this many changes are made.
const MAX_CHANGES: usize = 2_000;
const MAX_REQUESTS: usize = 200;

/// One change a watch saw on a ticket.
#[allow(dead_code)] // See [`Ledger::ours`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change<'a> {
    /// A comment, by the tracker's id.
    Comment(&'a str),
    /// The ticket reached the status with this name at or after `since`
    /// (epoch ms: the watch's read before this one). The tracker gives a
    /// move no id, so it is told by where it led and when.
    Status { name: &'a str, since: i64 },
    /// The ticket is new.
    Created,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(super) enum Made {
    Comment { id: String },
    Status { name: String },
    Created,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Entry {
    /// The ticket's page: its key and site in one.
    ticket: String,
    /// When it was sent (epoch ms).
    at: i64,
    #[serde(flatten)]
    made: Made,
}

/// One submit that was sent, by the id its form gave it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Sent {
    id: String,
    /// What it asked for, so an id reused for something else is noticed.
    print: String,
    /// None while the answer is awaited, or the hub stopped before it came.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outcome: Option<Outcome>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    changes: Vec<Entry>,
    #[serde(default)]
    requests: Vec<Sent>,
}

#[derive(Default)]
struct State {
    file: File,
    /// Submits being worked on now: id to what it asks for.
    running: BTreeMap<String, String>,
}

pub(crate) struct Ledger {
    path: Option<PathBuf>,
    state: Mutex<State>,
}

/// What [`Ledger::begin`] says about a submit.
#[derive(Debug, PartialEq)]
pub(super) enum Begin {
    /// Go ahead; [`Ledger::finish`] ends it.
    New,
    /// It was sent before: this is what came of it (`None`: not known).
    Sent(Option<Box<Outcome>>),
    /// The same submit is still being worked on.
    Running,
    /// Another submit is asking for exactly this now.
    Twin,
    /// The id was used for a different change.
    Reused,
}

fn bound<T>(rows: &mut Vec<T>, max: usize) {
    let extra = rows.len().saturating_sub(max);
    rows.drain(..extra);
}

impl Ledger {
    /// `None` keeps it in memory (tests, a hub without a config directory).
    pub(crate) fn open(path: Option<PathBuf>) -> Self {
        let file = path
            .as_ref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| match serde_json::from_slice(&bytes) {
                Ok(file) => Some(file),
                Err(error) => {
                    eprintln!("the ticket change record was unreadable and starts empty: {error}");
                    None
                }
            })
            .unwrap_or_default();
        Self {
            path,
            state: Mutex::new(State {
                file,
                running: BTreeMap::new(),
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether this hub made `change` on the ticket at `url` (its page). For
    /// the ticket watch, which marks its own reads.
    #[allow(dead_code)] // The ticket watch is the next phase.
    pub(crate) fn ours(&self, url: &str, change: Change) -> bool {
        self.state()
            .file
            .changes
            .iter()
            .any(|entry| match (&entry.made, change) {
                _ if entry.ticket != url => false,
                (Made::Comment { id }, Change::Comment(seen)) => id == seen,
                (Made::Status { name }, Change::Status { name: seen, since }) => {
                    name == seen && entry.at >= since
                }
                (Made::Created, Change::Created) => true,
                _ => false,
            })
    }

    pub(super) fn begin(&self, id: &str, print: &str) -> Begin {
        let mut state = self.state();
        if let Some(was) = state.running.get(id) {
            return if was == print {
                Begin::Running
            } else {
                Begin::Reused
            };
        }
        if let Some(sent) = state.file.requests.iter().find(|r| r.id == id) {
            return if sent.print == print {
                Begin::Sent(sent.outcome.clone().map(Box::new))
            } else {
                Begin::Reused
            };
        }
        if state.running.values().any(|was| was == print) {
            return Begin::Twin;
        }
        state.running.insert(id.to_owned(), print.to_owned());
        Begin::New
    }

    /// The request is about to leave: from here a lost answer is "may have
    /// happened", and that survives a restart.
    pub(super) fn sending(&self, id: &str, print: &str) {
        self.update(|file| {
            file.requests.push(Sent {
                id: id.to_owned(),
                print: print.to_owned(),
                outcome: None,
            });
            bound(&mut file.requests, MAX_REQUESTS);
        });
    }

    /// The submit ended with `outcome`. One that changed nothing is
    /// forgotten, so the same form can be sent again.
    pub(super) fn finish(&self, id: &str, outcome: &Outcome) {
        self.update(|file| match outcome {
            Outcome::Done { .. } | Outcome::Uncertain { .. } => {
                if let Some(sent) = file.requests.iter_mut().find(|r| r.id == id) {
                    sent.outcome = Some(outcome.clone());
                }
            }
            _ => file.requests.retain(|r| r.id != id),
        });
        self.state().running.remove(id);
    }

    pub(super) fn record(&self, ticket: String, at: i64, made: Made) {
        self.update(|file| {
            file.changes.push(Entry { ticket, at, made });
            bound(&mut file.changes, MAX_CHANGES);
        });
    }

    /// The change stands for this run even when it cannot be written, so a
    /// full disk neither blocks a write that Jira already took nor sends one
    /// twice.
    fn update(&self, change: impl FnOnce(&mut File)) {
        let mut state = self.state();
        let was = state.file.clone();
        change(&mut state.file);
        if state.file == was {
            return;
        }
        if let Err(error) = self.store(&state.file) {
            eprintln!("could not save the ticket change record: {error}");
        }
    }

    fn store(&self, file: &File) -> Result<()> {
        match &self.path {
            Some(path) => crate::services::shell::config::atomic_bytes(
                path,
                &serde_json::to_vec_pretty(file)?,
            ),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://acme.test/browse/PROJ-7";

    #[test]
    fn our_changes_persist_within_a_bound_and_are_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ticket-writes.json");
        let ledger = Ledger::open(Some(path.clone()));
        ledger.record(URL.into(), 100, Made::Comment { id: "10".into() });
        ledger.record(
            URL.into(),
            200,
            Made::Status {
                name: "Done".into(),
            },
        );
        ledger.record("https://acme.test/browse/PROJ-8".into(), 300, Made::Created);
        let again = Ledger::open(Some(path.clone()));
        assert!(again.ours(URL, Change::Comment("10")));
        assert!(!again.ours(URL, Change::Comment("11")));
        assert!(!again.ours("https://acme.test/browse/PROJ-8", Change::Comment("10")));
        assert!(again.ours(
            URL,
            Change::Status {
                name: "Done",
                since: 200
            }
        ));
        let moved_later_by_someone_else = Change::Status {
            name: "Done",
            since: 201,
        };
        assert!(!again.ours(URL, moved_later_by_someone_else));
        assert!(again.ours("https://acme.test/browse/PROJ-8", Change::Created));
        assert!(!again.ours(URL, Change::Created));

        for n in 0..MAX_CHANGES {
            again.state().file.changes.push(Entry {
                ticket: URL.into(),
                at: 0,
                made: Made::Comment {
                    id: format!("x{n}"),
                },
            });
        }
        again.record(URL.into(), 1, Made::Comment { id: "last".into() });
        let again = Ledger::open(Some(path));
        assert_eq!(again.state().file.changes.len(), MAX_CHANGES);
        assert!(again.ours(URL, Change::Comment("last")));
        assert!(!again.ours(URL, Change::Comment("10")), "the oldest goes");
    }

    #[test]
    fn a_submit_is_sent_once_even_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ticket-writes.json");
        let ledger = Ledger::open(Some(path.clone()));
        assert_eq!(ledger.begin("one", "p"), Begin::New);
        assert_eq!(ledger.begin("one", "p"), Begin::Running);
        assert_eq!(ledger.begin("one", "q"), Begin::Reused);
        assert_eq!(ledger.begin("two", "p"), Begin::Twin);
        ledger.sending("one", "p");
        // The hub stops here: the next one does not know what became of it.
        let ledger = Ledger::open(Some(path));
        assert_eq!(ledger.begin("one", "p"), Begin::Sent(None));
        // One that changed nothing can be sent again.
        assert_eq!(ledger.begin("three", "r"), Begin::New);
        ledger.sending("three", "r");
        ledger.finish(
            "three",
            &Outcome::Rejected {
                message: "no".into(),
            },
        );
        assert_eq!(ledger.begin("three", "r"), Begin::New);
    }

    #[test]
    fn a_record_that_cannot_be_written_holds_for_this_run() {
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, "").unwrap();
        let ledger = Ledger::open(Some(blocked.join("ticket-writes.json")));
        ledger.record(URL.into(), 1, Made::Created);
        assert!(ledger.ours(URL, Change::Created));
    }
}
