//! Pull requests through the watch: real links and a stand-in provider,
//! with the messages caught before they reach an engine.
use super::*;
use crate::services::sessions::service::{send::MessageOutcome, watch::Watch};
use crate::services::workspace::pull_requests::{
    links::Links,
    tests::{Reply, Seen, fake, git, query_text},
};
use claudemon::daemon::{
    ServeConfig,
    embedded::{EmbeddedDaemon, Options as EngineOptions},
};
use serde_json::json;
use std::sync::Mutex;

const GITHUB_PR: &str = "https://github.com/o/r/pull/3";
const AZURE_PR: &str = "https://dev.azure.com/contoso/Fabrikam/_git/web/pullrequest/31";

/// A session service with idle sessions, over a real engine that nothing is
/// sent to.
struct Rig {
    sessions: Arc<Sessions>,
    sent: Mutex<Vec<(String, String)>>,
    engine: EmbeddedDaemon,
    hub: crate::Hub,
    dir: tempfile::TempDir,
    _single_engine: tokio::sync::MutexGuard<'static, ()>,
}

impl Host for Rig {
    fn live(&self) -> Vec<String> {
        self.sessions.live()
    }
    fn idle(&self, session: &str) -> bool {
        self.sessions.idle(session)
    }
    async fn tell(&self, session: &str, text: &str) -> MessageOutcome {
        self.sent
            .lock()
            .unwrap()
            .push((session.into(), text.into()));
        MessageOutcome::Delivered(json!({"ok": true}))
    }
}

impl Rig {
    async fn new(ids: &[&str], cwd: &str) -> Result<Self> {
        let single_engine = crate::backend::ENGINE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir()?;
        let mut engine = EmbeddedDaemon::start_with_options(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: dir.path().join("state.db"),
            },
            EngineOptions {
                usage_poll_on_boot: Some(false),
            },
        )?;
        engine.ready().await?;
        let hub = crate::Hub::start(crate::Options::default())?;
        hub.ready().await?;
        let rows: crate::services::Rows = Default::default();
        for id in ids {
            rows.write().unwrap().insert(
                workspacer_kernel::SessionId::new(*id),
                json!({"sessionId": id, "status": "idle", "mode": "input", "cwd": cwd}),
            );
        }
        let sessions = Arc::new(Sessions {
            pull_requests: None,
            references: None,
            dismissals: Default::default(),
            confirmed: Default::default(),
            tokens: None,
            config_dir: None,
            mutations: tokio::sync::Mutex::new(()),
            engine: engine.client(),
            rows,
            remote_proxies: Default::default(),
            roster: Default::default(),
            hub: hub.handle(),
            lifecycle: None,
            fleet: Arc::new(crate::services::fleet::hooks::SessionHooks::default()),
            history: None,
            lineage: None,
            wakes: None,
            workflow_artifacts: None,
            enrichers: Default::default(),
            titles: None,
            queue: Default::default(),
            announced: Default::default(),
            idle_resumes: Default::default(),
            evicted: Default::default(),
        });
        Ok(Self {
            sessions,
            sent: Default::default(),
            engine,
            hub,
            dir,
            _single_engine: single_engine,
        })
    }

    /// One pass of a watch that has just started (so everything is due),
    /// and who was told what.
    async fn pass(&self, service: &Arc<Service>) -> Vec<(String, String)> {
        let adapter = PullRequests::new(&self.sessions, service.clone());
        Watch::default().pass(self, &adapter).await;
        std::mem::take(&mut self.sent.lock().unwrap())
    }

    async fn close(self) -> Result<()> {
        self.hub.shutdown()?;
        self.engine.shutdown().await?;
        Ok(())
    }
}

/// The pull request's threads: (thread id, its comment ids).
type Discussion = Arc<Mutex<Vec<(u64, Vec<u64>)>>>;

fn github(discussion: Discussion) -> Reply {
    Arc::new(move |request: &Seen| {
        let pr = json!({"id": "PR", "number": 3, "title": "Add login", "url": GITHUB_PR,
            "state": "OPEN", "headRefName": "feature/login", "baseRefName": "main",
            "author": {"login": "dj"}, "isCrossRepository": false});
        let query = query_text(request);
        let data = if query.contains("addPullRequestReviewThreadReply") {
            json!({"addPullRequestReviewThreadReply": {"comment": {"id": "C2", "body": "Done"}}})
        } else if query.contains("pullRequests(") {
            json!({"repository": {"pullRequests": {"nodes": [pr]}}})
        } else if query.contains("reviewThreads(") {
            let threads: Vec<Value> = discussion
                .lock()
                .unwrap()
                .iter()
                .map(|(thread, comments)| {
                    let comments: Vec<Value> = comments
                        .iter()
                        .map(|id| json!({"id": format!("C{id}"), "body": format!("say {id}")}))
                        .collect();
                    json!({"id": format!("T{thread}"), "isResolved": false,
                        "comments": {"nodes": comments}})
                })
                .collect();
            json!({"repository": {"pullRequest": {"reviewThreads": {"nodes": threads}}}})
        } else {
            json!({"repository": {"pullRequest": pr}})
        };
        (200, json!({"data": data}))
    })
}

fn azure(discussion: Discussion) -> Reply {
    Arc::new(move |request: &Seen| {
        if request.method == "POST" && request.path.ends_with("/threads") {
            return (
                200,
                json!({"id": 3, "comments": [{"id": 1, "content": "Hi"}]}),
            );
        }
        if request.method == "POST" {
            return (200, json!({"id": 2, "content": "Fixed"}));
        }
        if !request.path.ends_with("/threads") {
            return (200, json!({"pullRequestId": 31, "status": "active"}));
        }
        let threads: Vec<Value> = discussion
            .lock()
            .unwrap()
            .iter()
            .map(|(thread, comments)| {
                let comments: Vec<Value> = comments
                    .iter()
                    .map(|id| json!({"id": id, "content": format!("say {thread}/{id}")}))
                    .collect();
                json!({"id": thread, "status": "active", "comments": comments})
            })
            .collect();
        (200, json!({"value": threads}))
    })
}

/// A link that has been read before, with `seen` already told.
fn read_before(url: &str, seen: &[&str]) -> Link {
    let mut link = Link::new(url.into(), Source::User, None);
    link.checked_at = Some(1);
    link.seen = seen.iter().map(|s| (*s).to_owned()).collect();
    link
}

fn count(seen: &Mutex<Vec<Seen>>, needle: &str) -> usize {
    let seen = seen.lock().unwrap();
    seen.iter()
        .filter(|r| query_text(r).contains(needle))
        .count()
}

#[tokio::test]
async fn both_sessions_on_one_pull_request_are_told_from_one_read() -> Result<()> {
    let rig = Rig::new(&["a", "b"], "").await?;
    let discussion: Discussion = Arc::new(Mutex::new(vec![(1, vec![1, 2])]));
    let (service, requests) = fake(github(discussion)).await;
    let service = Arc::new(service);
    service.links.set("a", read_before(GITHUB_PR, &["C1"]))?;
    service.links.set("b", read_before(GITHUB_PR, &["C1"]))?;
    let told = rig.pass(&service).await;
    let ids: Vec<&str> = told.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
    assert!(told[1].1.contains("say 2") && !told[1].1.contains("say 1"));
    assert_eq!(count(&requests, "reviewThreads("), 1);
    for id in ["a", "b"] {
        let link = service.links.get(id).unwrap();
        assert!(link.seen.contains("C2"));
        assert_eq!(link.unresolved, Some(1));
        assert_eq!(link.pull_request.unwrap().title, "Add login");
    }
    assert!(rig.pass(&service).await.is_empty());
    rig.close().await
}

#[tokio::test]
async fn a_busy_session_keeps_its_news_until_it_is_idle() -> Result<()> {
    let rig = Rig::new(&["a"], "").await?;
    let discussion: Discussion = Arc::new(Mutex::new(vec![(1, vec![1])]));
    let (service, _) = fake(github(discussion)).await;
    let service = Arc::new(service);
    service.links.set("a", read_before(GITHUB_PR, &[]))?;
    let mode = |mode: &str| {
        let mut rows = rig.sessions.rows.write().unwrap();
        rows.get_mut("a").unwrap()["mode"] = json!(mode);
    };
    mode("responding");
    assert!(rig.pass(&service).await.is_empty());
    let link = service.links.get("a").unwrap();
    assert!(link.seen.is_empty(), "not told, so not seen");
    assert_eq!(link.unresolved, Some(1), "but its row is current");
    mode("input");
    assert_eq!(rig.pass(&service).await.len(), 1);
    rig.close().await
}

#[tokio::test]
async fn sessions_sharing_a_directory_share_the_lookup_and_all_link() -> Result<()> {
    let repo = tempfile::tempdir()?;
    git(repo.path(), &["init", "-q", "-b", "feature/login"]);
    git(
        repo.path(),
        &["remote", "add", "origin", "git@github.com:o/r.git"],
    );
    let cwd = repo.path().to_str().unwrap();
    let rig = Rig::new(&["a", "b", "unlinked"], cwd).await?;
    let discussion: Discussion = Arc::new(Mutex::new(vec![(1, vec![1])]));
    let (service, requests) = fake(github(discussion)).await;
    let service = Arc::new(service);
    service.links.set("unlinked", Link::unlinked())?;
    let mut adapter = PullRequests::new(&rig.sessions, service.clone());
    adapter.auto_link().await;
    for id in ["a", "b"] {
        let link = service.links.get(id).expect(id);
        assert_eq!(link.url.as_deref(), Some(GITHUB_PR));
        assert_eq!(link.source, Source::Branch);
        assert!(link.seen.contains("C1"), "what is there is not news");
    }
    assert!(service.links.get("unlinked").unwrap().url.is_none());
    assert_eq!(count(&requests, "pullRequests("), 1);
    // The next lookup for the directory waits its time.
    service.links.forget("a")?;
    adapter.auto_link().await;
    assert_eq!(count(&requests, "pullRequests("), 1);
    rig.close().await
}

#[tokio::test]
async fn our_own_reply_is_not_news_after_a_restart() -> Result<()> {
    let rig = Rig::new(&["a"], "").await?;
    let discussion: Discussion = Arc::new(Mutex::new(vec![(1, vec![1])]));
    let (mut service, _) = fake(github(discussion.clone())).await;
    let path = rig.dir.path().join("pr-links.json");
    service.links = Arc::new(Links::open(path.clone()));
    service.links.set("a", read_before(GITHUB_PR, &["C1"]))?;
    let pr = service.parse(GITHUB_PR, None)?;
    service.reply(&pr, "T1", "Done").await?;
    discussion.lock().unwrap()[0].1.extend([2, 3]);
    // The hub restarts before it has read the reply back.
    let (mut restarted, _) = fake(github(discussion)).await;
    restarted.links = Arc::new(Links::open(path));
    let told = rig.pass(&Arc::new(restarted)).await;
    assert_eq!(told.len(), 1);
    assert!(told[0].1.contains("say 3") && !told[0].1.contains("say 2"));
    rig.close().await
}

#[tokio::test]
async fn an_azure_comment_is_known_by_its_thread() -> Result<()> {
    let rig = Rig::new(&["a"], "").await?;
    let discussion: Discussion = Arc::new(Mutex::new(vec![(1, vec![1]), (2, vec![1])]));
    let (service, _) = fake(azure(discussion.clone())).await;
    let service = Arc::new(service);
    service.links.set("a", read_before(AZURE_PR, &["1/1"]))?;
    let told = rig.pass(&service).await;
    assert_eq!(told.len(), 1);
    assert!(told[0].1.contains("say 2/1") && !told[0].1.contains("say 1/1"));
    // Our reply is comment 2 of thread 1; thread 2's comment 2 is not ours.
    // Our own new thread is 3.
    let pr = service.parse(AZURE_PR, None)?;
    service.reply(&pr, "1", "Fixed").await?;
    service.comment(&pr, "Hi").await?;
    *discussion.lock().unwrap() = vec![(1, vec![1, 2]), (2, vec![1, 2]), (3, vec![1])];
    let told = rig.pass(&service).await;
    assert_eq!(told.len(), 1);
    assert!(told[0].1.contains("say 2/2") && !told[0].1.contains("say 1/2"));
    assert!(!told[0].1.contains("say 3/1"));
    rig.close().await
}

#[tokio::test]
async fn azure_links_from_an_older_file_are_not_announced_again() -> Result<()> {
    let rig = Rig::new(&["a"], "").await?;
    let discussion: Discussion = Arc::new(Mutex::new(vec![(1, vec![1, 2]), (2, vec![1])]));
    let (mut service, _) = fake(azure(discussion.clone())).await;
    let path = rig.dir.path().join("pr-links.json");
    // As 0.171.0 wrote it.
    std::fs::write(
        &path,
        serde_json::to_vec(&json!({"sessions": {
            "a": {"url": AZURE_PR, "source": "user", "linkedAt": 1, "checkedAt": 2,
                  "seen": ["1", "2"]},
            "off": {"url": null, "source": "user", "linkedAt": 1},
        }}))?,
    )?;
    service.links = Arc::new(Links::open(path.clone()));
    let service = Arc::new(service);
    assert!(rig.pass(&service).await.is_empty());
    let kept = Links::open(path);
    let seen: Vec<String> = kept.get("a").unwrap().seen.into_iter().collect();
    assert_eq!(seen, ["1/1", "1/2", "2/1"]);
    assert!(kept.get("off").is_some_and(|l| l.url.is_none()));
    // From here on a new thread's first comment is news, as it was not.
    discussion.lock().unwrap().push((3, vec![1]));
    let told = rig.pass(&service).await;
    assert_eq!(told.len(), 1);
    assert!(told[0].1.contains("say 3/1"));
    rig.close().await
}

/// Linking the same pull request again keeps what the agent has yet to hear.
#[tokio::test]
async fn linking_again_does_not_swallow_waiting_comments() -> Result<()> {
    let mut rig = Rig::new(&["a"], "").await?;
    let discussion: Discussion = Arc::new(Mutex::new(vec![(1, vec![1, 2])]));
    let (service, _) = fake(github(discussion)).await;
    let service = Arc::new(service);
    Arc::get_mut(&mut rig.sessions).unwrap().pull_requests = Some(service.clone());
    service.links.set("a", read_before(GITHUB_PR, &["C1"]))?;
    let pr = service
        .pull_request(&service.parse(GITHUB_PR, None)?)
        .await?;
    rig.sessions
        .link_opened_pull_request("a".into(), pr, Source::User)
        .await?;
    let told = rig.pass(&service).await;
    assert_eq!(told.len(), 1);
    assert!(told[0].1.contains("say 2"));
    rig.close().await
}

/// The task the hub's life hangs on survives a watch that panics.
#[tokio::test]
async fn the_watch_task_outlives_a_panicking_pass() -> Result<()> {
    let mut rig = Rig::new(&["a"], "/nowhere").await?;
    let (service, _) = fake(github(Default::default())).await;
    Arc::get_mut(&mut rig.sessions).unwrap().pull_requests = Some(Arc::new(service));
    let rows = rig.sessions.rows.clone();
    let poisoned = std::thread::spawn(move || {
        let _rows = rows.write().unwrap();
        panic!("every later read of the rows panics too");
    });
    assert!(poisoned.join().is_err());
    let watch = tokio::spawn(rig.sessions.clone().run_link_watch());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!watch.is_finished());
    watch.abort();
    rig.close().await
}
