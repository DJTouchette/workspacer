//! What the files of a Claude workflow run tell of its agents. Their
//! transcripts are read like any subagent's ([`super::claude_subagents`]);
//! they only lie a folder deeper:
//!
//! ```text
//! <session>/subagents/workflows/wf_<run>/agent-<id>.jsonl, agent-<id>.meta.json
//! <session>/subagents/workflows/wf_<run>/journal.jsonl   {type: started|result, agentId}
//! <session>/workflows/wf_<run>.json                      written once, when the run ends
//! ```
use super::state::{SessionMode, SessionState, SubagentInfo, SubagentStatus, Transport};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

/// A journal larger than this is not read: its agents end by their own files.
const MAX_JOURNAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_CACHED_JOURNALS: usize = 256;

/// How long an agent that writes nothing still counts as at work when nothing
/// says that its run is. A stream names its runs; of a terminal's only the
/// files tell, and a command can take minutes.
const QUIET_IN_STREAM: Duration = Duration::from_secs(30);
const QUIET_IN_TERMINAL: Duration = Duration::from_secs(10 * 60);

/// Whether `name` is one Claude gives the folder of a run.
pub(super) fn is_run(name: &str) -> bool {
    name.len() <= 128
        && name.strip_prefix("wf_").is_some_and(|id| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        })
}

/// One run, as its files stand.
pub(super) struct Run {
    pub id: String,
    /// The agents whose last word in the journal is a result.
    done: Arc<HashSet<String>>,
    /// When the run said that it was over, if it did.
    ended: Option<SystemTime>,
}

/// The transcript of an agent as it stands.
pub(super) struct Said {
    /// When it was last written.
    pub at: SystemTime,
    /// The stamp of the last row in it.
    pub last: Option<i64>,
    /// That says that the agent is done. Not all do: one can end with its
    /// result as a call.
    pub is_done: bool,
}

impl Run {
    /// Of the run `id` whose folder is `folder`, of the session with `base`
    /// for its own; both are resolved (blocking).
    pub(super) fn read(id: &str, folder: &Path, base: &Path) -> Self {
        let ended = base.join("workflows").join(format!("{id}.json"));
        Self {
            id: id.to_owned(),
            done: done_in(&folder.join("journal.jsonl")),
            ended: plain_file(&ended).and_then(|meta| meta.modified().ok()),
        }
    }

    /// Settle whether `child` of this run is at work.
    pub(super) fn settle(&self, child: &mut SubagentInfo, state: &SessionState, said: &Said) {
        child.workflow_run = Some(self.id.clone());
        let was = (child.status, child.completed_at);
        let last = said.last.unwrap_or_else(|| unix_ms(said.at));
        let (cut_off, at) = &state.cut_off_agents;
        let was_over = was.1.max(Some(*at).filter(|_| cut_off.contains(&child.id)));
        // A run that is resumed goes on in the files it has.
        let went_on = was_over.is_none_or(|at| last > at);
        let is_over = said.is_done
            || self.done.contains(&child.id)
            || self.ended.is_some_and(|ended| ended >= said.at)
            || state.mode == SessionMode::Stopped
            || was.0 == SubagentStatus::Complete && !went_on
            || !is_run_at_work(state, said.at);
        if is_over {
            child.status = SubagentStatus::Complete;
            if was.0 != SubagentStatus::Complete || went_on {
                child.completed_at = Some(last);
            }
        } else {
            child.status = SubagentStatus::Running;
            child.completed_at = None;
        }
    }
}

fn is_run_at_work(state: &SessionState, said: SystemTime) -> bool {
    let quiet = match state.transport {
        Transport::Stream => QUIET_IN_STREAM,
        _ => QUIET_IN_TERMINAL,
    };
    let mut tasks = state.background_task_list.iter();
    tasks.any(|task| task.task_type == "local_workflow" && task.is_running())
        || said.elapsed().is_ok_and(|silent| silent < quiet)
}

fn unix_ms(at: SystemTime) -> i64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// A file that is there itself, not by a link.
fn plain_file(path: &Path) -> Option<std::fs::Metadata> {
    let is_itself = path.canonicalize().is_ok_and(|real| real == path);
    let meta = std::fs::metadata(path).ok()?;
    (is_itself && meta.is_file()).then_some(meta)
}

type Stamp = (u64, Option<SystemTime>);
type Journals = HashMap<PathBuf, (Stamp, Arc<HashSet<String>>)>;
/// A live session's runs are looked at every few seconds.
static JOURNALS: LazyLock<Mutex<Journals>> = LazyLock::new(Default::default);

fn done_in(journal: &Path) -> Arc<HashSet<String>> {
    let Some(meta) = plain_file(journal).filter(|meta| meta.len() <= MAX_JOURNAL_BYTES) else {
        return Arc::default();
    };
    let stamp = (meta.len(), meta.modified().ok());
    if let Some((known, done)) = JOURNALS.lock().unwrap().get(journal) {
        if *known == stamp {
            return done.clone();
        }
    }
    let Ok(rows) = std::fs::read(journal) else {
        return Arc::default();
    };
    let done = Arc::new(done_of(&rows));
    let mut journals = JOURNALS.lock().unwrap();
    if journals.len() >= MAX_CACHED_JOURNALS {
        journals.clear();
    }
    journals.insert(journal.to_owned(), (stamp, done.clone()));
    done
}

/// An agent that was cut off is started again when its run is resumed.
fn done_of(rows: &[u8]) -> HashSet<String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        #[serde(rename = "type")]
        kind: String,
        agent_id: String,
    }
    let mut done = HashSet::new();
    for row in rows.split(|b| *b == b'\n') {
        let Ok(row) = serde_json::from_slice::<Row>(row) else {
            continue;
        };
        let id = row.agent_id.strip_prefix("agent-").unwrap_or(&row.agent_id);
        match row.kind.as_str() {
            "result" => done.insert(id.to_owned()),
            "started" => done.remove(id),
            _ => false,
        };
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::claude_subagents::{artifacts, child_files, is_a_child_shut, MAX_CHILDREN};
    use crate::session::{transcript, SessionStore};
    use serde_json::{json, Value};

    struct Session {
        dir: tempfile::TempDir,
        main: PathBuf,
    }

    impl Session {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap().join("projects");
            transcript::allow_root(&root);
            let main = root.join("-work/s.jsonl");
            std::fs::create_dir_all(main.parent().unwrap()).unwrap();
            std::fs::write(&main, "").unwrap();
            Self { dir, main }
        }

        fn run(&self, run: &str) -> PathBuf {
            let runs = self.main.with_extension("").join("subagents/workflows");
            let folder = runs.join(run);
            std::fs::create_dir_all(&folder).unwrap();
            folder
        }

        fn state(&self) -> SessionState {
            let mut state = SessionState::new("s".into(), Some("/work".into()));
            state.provider = "claude".into();
            state.mode = SessionMode::Input;
            state.transcript_path = Some(self.main.to_string_lossy().into_owned());
            state
        }
    }

    fn speaks(folder: &Path, id: &str, stop: Option<&str>) {
        let now = time::OffsetDateTime::now_utc();
        let now = now.format(&time::format_description::well_known::Rfc3339);
        let row = json!({"type": "assistant", "timestamp": now.unwrap(), "message": {
            "stop_reason": stop, "content": [{"type": "text", "text": "looking"}]
        }});
        std::fs::write(folder.join(format!("agent-{id}.jsonl")), format!("{row}\n")).unwrap();
    }

    fn journal(folder: &Path, rows: &[(&str, &str)]) {
        let row = |(kind, id): &(&str, &str)| json!({"type": kind, "agentId": id}).to_string();
        let rows: Vec<_> = rows.iter().map(row).collect();
        std::fs::write(folder.join("journal.jsonl"), rows.join("\n")).unwrap();
    }

    async fn at_work(state: &SessionState) -> Vec<(String, bool)> {
        let agents = artifacts(state).await.into_iter();
        let mut agents: Vec<_> = agents
            .map(|sub| (sub.id, sub.status == SubagentStatus::Running))
            .collect();
        agents.sort();
        agents
    }

    fn is(agents: &[(&str, bool)]) -> Vec<(String, bool)> {
        let owned = agents
            .iter()
            .map(|(id, at_work)| (id.to_string(), *at_work));
        owned.collect()
    }

    #[tokio::test]
    async fn an_agent_is_done_when_the_journal_or_its_run_or_its_last_word_says_so() {
        let session = Session::new();
        let folder = session.run("wf_1-a");
        for id in ["a", "b", "c"] {
            speaks(&folder, id, (id == "c").then_some("end_turn"));
        }
        journal(
            &folder,
            &[("started", "a"), ("started", "b"), ("result", "a")],
        );
        let mut state = session.state();
        let running = is(&[("a", false), ("b", true), ("c", false)]);
        assert_eq!(at_work(&state).await, running);
        // Started again, as its run was resumed.
        journal(
            &folder,
            &[("result", "a"), ("started", "a"), ("result", "b")],
        );
        let other = is(&[("a", true), ("b", false), ("c", false)]);
        assert_eq!(at_work(&state).await, other);

        state.mode = SessionMode::Stopped;
        let none = is(&[("a", false), ("b", false), ("c", false)]);
        assert_eq!(at_work(&state).await, none);
        state.mode = SessionMode::Input;
        let ended = session.main.with_extension("").join("workflows");
        std::fs::create_dir(&ended).unwrap();
        std::fs::write(ended.join("wf_1-a.json"), "{}").unwrap();
        assert_eq!(at_work(&state).await, none);
    }

    #[tokio::test]
    async fn a_silent_agent_is_at_work_for_as_long_as_its_run_is() {
        let session = Session::new();
        let folder = session.run("wf_1-a");
        speaks(&folder, "a", None);
        let old = SystemTime::now() - Duration::from_secs(60);
        let path = folder.join("agent-a.jsonl");
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(old).unwrap();
        let mut state = session.state();
        state.transport = Transport::Pty;
        assert_eq!(at_work(&state).await, is(&[("a", true)]));
        state.transport = Transport::Stream;
        assert_eq!(at_work(&state).await, is(&[("a", false)]));
        let task = crate::session::background_tasks::BackgroundTask::new("w", "local_workflow", 1);
        state.background_task_list = vec![task];
        assert_eq!(at_work(&state).await, is(&[("a", true)]));
    }

    #[tokio::test]
    async fn the_newest_agents_of_runs_are_listed_beside_the_sessions_own() {
        let session = Session::new();
        let folder = session.run("wf_1-a");
        let many = MAX_CHILDREN + 9;
        for n in 0..many {
            speaks(&folder, &format!("w{n}"), Some("end_turn"));
            let path = folder.join(format!("agent-w{n}.jsonl"));
            let at = SystemTime::now() - Duration::from_secs(1000 - n as u64);
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(at).unwrap();
        }
        speaks(folder.parent().unwrap().parent().unwrap(), "own", None);

        let store = SessionStore::new();
        store.register_managed("s", "/work", "claude");
        let path = session.main.to_string_lossy().into_owned();
        let look = async || {
            let mut state = store.get("s").unwrap();
            state.transcript_path = Some(path.clone());
            let found = artifacts(&state).await;
            store.enrich_claude_artifacts(&state, &path, found);
            store.get("s").unwrap().subagents
        };
        let listed = look().await;
        assert_eq!(listed.len(), MAX_CHILDREN + 1);
        assert!(listed.iter().all(|sub| sub.id != "w8"));
        assert!(listed.iter().any(|sub| sub.id == "w9"));
        // One more of them takes the place of the oldest.
        speaks(&folder, "new", Some("end_turn"));
        let listed = look().await;
        assert_eq!(listed.len(), MAX_CHILDREN + 1);
        assert!(listed.iter().all(|sub| sub.id != "w9"));
        assert!(listed.iter().any(|sub| sub.id == "new"));

        let row = serde_json::to_value(crate::session::snapshot::SessionSnapshot::from_state(
            &store.get("s").unwrap(),
            None,
        ));
        let row = row.unwrap();
        assert_eq!(row["subagents"].as_array().unwrap().len(), 1);
        assert_eq!(
            row["workflow_agents"].as_array().unwrap().len(),
            MAX_CHILDREN
        );
        assert_eq!(row["subagents"][0]["workflowRun"], Value::Null);
        // All of them are saved.
        assert_eq!(child_files(&session.main).await.len(), many + 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn no_link_leads_to_anothers_run() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let session = Session::new();
        let folder = session.run("wf_1-a");
        speaks(&folder, "a", None);
        let elsewhere = session.dir.path().join("wf_2-b");
        std::fs::create_dir(&elsewhere).unwrap();
        speaks(&elsewhere, "b", None);
        let runs = folder.parent().unwrap();
        symlink(&elsewhere, runs.join("wf_2-b")).unwrap();
        symlink(
            elsewhere.join("agent-b.jsonl"),
            folder.join("agent-b.jsonl"),
        )
        .unwrap();
        std::fs::create_dir(runs.join("other")).unwrap();
        speaks(&runs.join("other"), "c", None);
        let found = child_files(&session.main).await;
        let found: Vec<_> = found.into_iter().map(|(id, _)| id).collect();
        assert_eq!(found, ["a"]);
        assert_eq!(at_work(&session.state()).await, is(&[("a", true)]));

        // Root may read everything.
        let mains = [session.main.clone()];
        assert!(!is_a_child_shut(&mains));
        let shut = std::fs::Permissions::from_mode(0);
        std::fs::set_permissions(folder.join("agent-a.jsonl"), shut).unwrap();
        if std::fs::File::open(folder.join("agent-a.jsonl")).is_err() {
            assert!(is_a_child_shut(&mains));
        }
    }
}
