//! Which rollout a Codex terminal is on, where nobody says who has a file open
//! (Windows): by its folder and by when its thread began.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use super::{
    collect_rollouts, is_rollout, left_thread, recorded_threads, rollout_meta, rollout_of_terminal,
    runs,
};
use crate::session::{Provider, SessionMode, SessionStore, Transport};

/// How often a pass walks the whole sessions tree instead of the day dirs: a
/// backstop should Codex ever lay rollouts out somewhere [`day_dirs`] misses.
const FULL_WALK_EVERY: Duration = Duration::from_secs(30);

pub(super) struct Search {
    sessions: PathBuf,
    cwd: String,
    /// When the terminal's process started: its own thread begins later.
    launched: SystemTime,
    resumes: bool,
    walked: std::time::Instant,
    /// Files whose complete first line says that they are not the one.
    rejected: HashSet<PathBuf>,
}

/// A rollout that can be the terminal's.
struct Candidate {
    path: PathBuf,
    thread: String,
    began: SystemTime,
}

impl Search {
    #[cfg(windows)]
    pub(super) fn new(terminal: &super::Terminal) -> Self {
        let started = terminal.process.and_then(crate::session_load::started);
        Self {
            sessions: super::codex_home().unwrap_or_default().join("sessions"),
            cwd: terminal.cwd.clone(),
            launched: started.unwrap_or_else(SystemTime::now),
            resumes: terminal.resumes,
            walked: std::time::Instant::now(),
            rejected: HashSet::new(),
        }
    }

    /// The rollout, if only this session's terminal can have written it.
    /// Without that it is not guessed: a chat with another one's words in it
    /// is worse than one that waits.
    pub(super) fn pass(&mut self, store: &SessionStore, session_id: &str) -> Option<PathBuf> {
        let mut candidates = self.candidates();
        let left = left_thread(session_id);
        let recorded = recorded_threads();
        candidates.retain(|found| {
            let is_known = recorded.iter().any(|(session, thread)| {
                // A stopped session's own thread can be resumed in this one.
                let counts = !self.resumes || runs(store, session);
                session != session_id && *thread == found.thread && counts
            });
            !is_known && left.as_ref() != Some(&found.thread)
        });
        let [only] = &candidates[..] else {
            return None;
        };
        // Another terminal that was there when the thread began, and of which
        // nobody knows what it wrote.
        let others = store.list_where(|other| {
            other.session_id != session_id
                && other.provider == Provider::Codex
                && other.transport == Transport::Pty
                && (other.cwd.as_ref()).is_some_and(|cwd| paths_eq(cwd, &self.cwd))
                && SystemTime::from(other.started_at) <= only.began
                && (other.mode != SessionMode::Stopped
                    || SystemTime::from(other.updated_at) >= only.began)
        });
        let can_be_of_another = others
            .iter()
            .any(|other| rollout_of_terminal(&other.session_id).is_none());
        (!can_be_of_another).then(|| only.path.clone())
    }

    /// The rollouts in this folder whose thread began since the launch, or for
    /// one that resumes a thread, which were written to since.
    fn candidates(&mut self) -> Vec<Candidate> {
        let files = if self.walked.elapsed() >= FULL_WALK_EVERY {
            self.walked = std::time::Instant::now();
            collect_rollouts(&self.sessions)
        } else {
            // The root itself too: a flat layout costs one listing to honour.
            std::iter::once(self.sessions.clone())
                .chain(day_dirs(&self.sessions, self.launched, SystemTime::now()))
                .flat_map(|dir| rollouts_in(&dir))
                .collect()
        };
        // The clock of a file can be behind.
        let since = self.launched - Duration::from_secs(5);
        let mut found = Vec::new();
        for (path, modified) in files {
            if modified < since || self.rejected.contains(&path) {
                continue;
            }
            let (meta, is_final) = rollout_meta(&path);
            let candidate = meta.and_then(|meta| {
                let text = |key: &str| meta[key].as_str();
                let at = time::format_description::well_known::Rfc3339;
                let began = time::OffsetDateTime::parse(text("timestamp")?, &at).ok()?;
                let is_it = paths_eq(text("cwd")?, &self.cwd)
                    && meta["source"]["subagent"].is_null()
                    && (self.resumes || SystemTime::from(began) >= self.launched);
                is_it.then_some(Candidate {
                    thread: text("id")?.to_owned(),
                    began: began.into(),
                    path: path.clone(),
                })
            });
            if candidate.is_none() && is_final {
                self.rejected.insert(path);
            }
            found.extend(candidate);
        }
        found
    }
}

/// Compare two filesystem paths for equality, tolerant of the differences that
/// crop up between the cwd we spawn Codex with and the one it records in
/// `session_meta`: separator style (`\` vs `/`), a trailing separator, and — on
/// Windows — case. Without this the exact-string match in [`Search::candidates`]
/// can miss the right rollout and leave the GUI view empty.
fn paths_eq(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> String {
        let t = s.replace('\\', "/");
        let t = t.trim_end_matches('/');
        if cfg!(windows) {
            t.to_lowercase()
        } else {
            t.to_string()
        }
    }
    norm(a) == norm(b)
}

/// The `rollout-*.jsonl` files directly in `dir` (no recursion), with mtimes.
fn rollouts_in(dir: &Path) -> Vec<(PathBuf, std::time::SystemTime)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| is_rollout(&e.path()))
        .filter_map(|e| Some((e.path(), e.metadata().and_then(|m| m.modified()).ok()?)))
        .collect()
}

/// The `YYYY/MM/DD` directories a rollout created between `since` and `now`
/// can be in. Codex names the directory from its LOCAL clock; this build has
/// no local-offset source, but a local date is always within a day of the UTC
/// one, so every UTC date from the day before `since` to the day after `now`
/// covers both readings at any offset (and a midnight crossed mid-poll).
fn day_dirs(
    sessions_root: &Path,
    since: std::time::SystemTime,
    now: std::time::SystemTime,
) -> Vec<PathBuf> {
    let day = time::Duration::days(1);
    let first = (time::OffsetDateTime::from(since) - day).date();
    let last = (time::OffsetDateTime::from(now.max(since)) + day).date();
    let mut dirs = Vec::new();
    let mut date = first;
    // Bounded: for a session that said nothing in days the walk of the whole
    // tree is enough, and a wild clock jump must not list years here.
    while date <= last && dirs.len() < 8 {
        dirs.push(
            sessions_root
                .join(date.year().to_string())
                .join(format!("{:02}", u8::from(date.month())))
                .join(format!("{:02}", date.day())),
        );
        let Some(next) = date.next_day() else { break };
        date = next;
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::{forget_thread, record_thread, HomeInUse};
    use crate::session::conversation::tests::Scratch;

    /// A folder of rollouts, and the sessions in `/w`.
    struct Codex {
        home: Scratch,
        _in_use: HomeInUse,
        store: SessionStore,
        sessions: Vec<String>,
    }

    impl Codex {
        fn new() -> Self {
            let home = Scratch::new();
            Self {
                _in_use: HomeInUse::new(&home.0),
                home,
                store: SessionStore::new(),
                sessions: Vec::new(),
            }
        }

        fn folder(&self) -> PathBuf {
            self.home.0.join("sessions")
        }

        /// A session whose terminal starts now, and what looks for its rollout.
        fn launches(&mut self, resumes: bool) -> (String, Search) {
            let id = uuid::Uuid::new_v4().to_string();
            self.store.register_managed(&id, "/w", "codex");
            self.store.set_transport(&id, Transport::Pty);
            self.sessions.push(id.clone());
            let search = Search {
                sessions: self.folder(),
                cwd: "/w/".into(),
                launched: SystemTime::now(),
                resumes,
                walked: std::time::Instant::now(),
                rejected: HashSet::new(),
            };
            (id, search)
        }

        fn stops(&self, id: &str) {
            let keep = crate::session::PendingWrite::Keep;
            self.store.set_managed_mode(id, SessionMode::Stopped, keep);
        }

        /// The rollout of `thread`, which began at `began`, is written to now.
        fn writes(&self, thread: &str, began: SystemTime) -> PathBuf {
            self.writes_in(&self.folder(), "/w", thread, began)
        }

        fn writes_in(&self, dir: &Path, cwd: &str, thread: &str, began: SystemTime) -> PathBuf {
            std::fs::create_dir_all(dir).unwrap();
            let began = time::OffsetDateTime::from(began);
            let at = time::format_description::well_known::Rfc3339;
            let meta = serde_json::json!({
                "id": thread, "cwd": cwd, "timestamp": began.format(&at).unwrap(),
            });
            let row = serde_json::json!({"type": "session_meta", "payload": meta});
            let path = dir.join(format!("rollout-{thread}.jsonl"));
            std::fs::write(&path, format!("{row}\n")).unwrap();
            path
        }
    }

    impl Drop for Codex {
        fn drop(&mut self) {
            self.sessions.iter().for_each(|id| forget_thread(id));
        }
    }

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn a_thread_that_began_before_the_launch_is_not_taken_unless_it_is_resumed() {
        let mut codex = Codex::new();
        let old = codex.writes("old", SystemTime::now() - MINUTE);
        let (id, mut search) = codex.launches(false);
        assert_eq!(search.pass(&codex.store, &id), None);
        let own = codex.writes("own", SystemTime::now());
        assert_eq!(search.pass(&codex.store, &id), Some(own.clone()));

        std::fs::remove_file(own).unwrap();
        let (id, mut search) = codex.launches(true);
        // The one before looks no more.
        record_thread(&codex.sessions[0], "own");
        assert_eq!(search.pass(&codex.store, &id), Some(old));
    }

    #[test]
    fn a_rollout_that_another_session_has_is_not_taken_even_when_that_has_stopped() {
        let mut codex = Codex::new();
        let (id, mut search) = codex.launches(false);
        let (other, _) = codex.launches(false);
        codex.writes("theirs", SystemTime::now());
        record_thread(&other, "theirs");
        assert_eq!(search.pass(&codex.store, &id), None);
        codex.stops(&other);
        assert_eq!(search.pass(&codex.store, &id), None);
    }

    #[test]
    fn what_a_terminal_wrote_before_it_stopped_is_not_taken_for_anothers() {
        let mut codex = Codex::new();
        let (first, _) = codex.launches(false);
        let (second, mut of_second) = codex.launches(false);
        codex.writes("of-first", SystemTime::now());
        codex.stops(&first);
        assert_eq!(of_second.pass(&codex.store, &second), None);
        // One that began when the first was gone can only be the second's.
        codex.folder().read_dir().unwrap().for_each(|file| {
            std::fs::remove_file(file.unwrap().path()).unwrap();
        });
        let own = codex.writes("own", SystemTime::now());
        assert_eq!(of_second.pass(&codex.store, &second), Some(own));
    }

    #[test]
    fn two_that_start_together_wait_until_one_of_them_has_its_rollout() {
        let mut codex = Codex::new();
        let (first, mut of_first) = codex.launches(false);
        let (second, mut of_second) = codex.launches(false);
        codex.writes("a", SystemTime::now());
        assert_eq!(of_first.pass(&codex.store, &first), None);
        assert_eq!(of_second.pass(&codex.store, &second), None);
        let b = codex.writes("b", SystemTime::now());
        assert_eq!(of_first.pass(&codex.store, &first), None);
        assert_eq!(of_second.pass(&codex.store, &second), None);
        record_thread(&first, "a");
        assert_eq!(of_second.pass(&codex.store, &second), Some(b));
    }

    #[test]
    fn a_rollout_is_looked_for_in_todays_folder_and_now_and_then_in_all() {
        let mut codex = Codex::new();
        let (id, mut search) = codex.launches(false);
        let now = SystemTime::now();
        let today = day_dirs(&codex.folder(), now, now)[1].clone();
        let other = codex.writes_in(&today, "/other", "other", now);
        let own = codex.writes_in(&today, "/w", "own", now);
        assert_eq!(search.pass(&codex.store, &id), Some(own.clone()));
        // What is another folder's is not read again.
        assert!(search.rejected.contains(&other));

        std::fs::remove_file(own).unwrap();
        let stray = codex.folder().join("2020/01/01");
        let stray = codex.writes_in(&stray, "/w", "stray", now);
        assert_eq!(search.pass(&codex.store, &id), None);
        search.walked -= FULL_WALK_EVERY;
        assert_eq!(search.pass(&codex.store, &id), Some(stray));
    }

    #[test]
    fn paths_eq_tolerates_separators_and_trailing_slash() {
        assert!(paths_eq("/work/repo", "/work/repo/"));
        assert!(paths_eq("C:\\work\\repo", "C:/work/repo"));
        assert!(!paths_eq("/work/repo", "/work/other"));
    }

    #[cfg(windows)]
    #[test]
    fn paths_eq_is_case_insensitive_on_windows() {
        assert!(paths_eq("C:\\Work\\Repo", "c:/work/repo"));
    }

    #[test]
    fn day_dirs_span_the_utc_day_either_side() {
        let root = Path::new("/s");
        // 2026-10-23T00:30Z: local time anywhere is the 22nd, 23rd or 24th.
        let since = std::time::UNIX_EPOCH + Duration::from_secs(1_792_715_400);
        let dirs = day_dirs(root, since, since + Duration::from_secs(60));
        assert_eq!(
            dirs,
            ["22", "23", "24"]
                .iter()
                .map(|d| root.join("2026").join("10").join(d))
                .collect::<Vec<_>>()
        );
        // Polling across midnight adds the new day's neighbour.
        let dirs = day_dirs(root, since, since + Duration::from_secs(86_400));
        assert_eq!(
            dirs.last().unwrap(),
            &root.join("2026").join("10").join("25")
        );
    }
}
