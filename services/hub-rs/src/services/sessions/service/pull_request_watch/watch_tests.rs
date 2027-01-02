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
pub(in crate::services::sessions::service) struct Rig {
    pub(in crate::services::sessions::service) sessions: Arc<Sessions>,
    pub(in crate::services::sessions::service) sent: Mutex<Vec<(String, String)>>,
    engine: EmbeddedDaemon,
    hub: crate::Hub,
    pub(in crate::services::sessions::service) dir: tempfile::TempDir,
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
    pub(in crate::services::sessions::service) async fn new(
        ids: &[&str],
        cwd: &str,
    ) -> Result<Self> {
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
            ticket_proposals: None,
            references: None,
            dismissals: Default::default(),
            confirmed: Default::default(),
            tokens: None,
            config_dir: None,
            home_dir: Default::default(),
            mutations: tokio::sync::Mutex::new(()),
            publishing: Default::default(),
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
            sent: Default::default(),
            evicted: Default::default(),
            usage_pending: Default::default(),
            turn_ends: Default::default(),
            finishing: Default::default(),
            chat_items: Default::default(),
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

    pub(in crate::services::sessions::service) async fn client(
        &self,
    ) -> Result<crate::client::Client> {
        crate::client::Client::connect_service(&self.sessions.hub).await
    }

    /// A provider hook reaches the engine; the rows here do not follow.
    pub(in crate::services::sessions::service) async fn hook(
        &mut self,
        event: &str,
        session: &str,
    ) -> Result<()> {
        self.hook_with(event, session, json!({})).await
    }

    /// The same, with `more` in the hook's payload.
    pub(in crate::services::sessions::service) async fn hook_with(
        &mut self,
        event: &str,
        session: &str,
        more: Value,
    ) -> Result<()> {
        let mut payload = json!({"hook_event_name": event, "session_id": session,
            "cwd": "/nowhere"});
        for (key, value) in more.as_object().into_iter().flatten() {
            payload[key] = value.clone();
        }
        let hooks = self.engine.ready().await?.hook_addr;
        reqwest::Client::new()
            .post(format!("http://{hooks}/hook"))
            .json(&payload)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub(in crate::services::sessions::service) async fn close(self) -> Result<()> {
        self.hub.shutdown()?;
        self.engine.shutdown().await?;
        Ok(())
    }
}

/// The pull request's threads: (thread id, its comment ids).
type Discussion = Arc<Mutex<Vec<(u64, Vec<u64>)>>>;

fn github(discussion: Discussion) -> Reply {
    github_with(discussion, Default::default())
}

/// The same, with `fields` (state, reviews, commits, …) over the pull
/// request's own.
fn github_with(discussion: Discussion, fields: Arc<Mutex<Value>>) -> Reply {
    Arc::new(move |request: &Seen| {
        let mut pr = json!({"id": "PR", "number": 3, "title": "Add login", "url": GITHUB_PR,
            "state": "OPEN", "headRefName": "feature/login", "baseRefName": "main",
            "author": {"login": "dj"}, "isCrossRepository": false});
        for (key, value) in fields.lock().unwrap().as_object().into_iter().flatten() {
            pr[key] = value.clone();
        }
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
            pr["reviewThreads"] = json!({"nodes": threads});
            json!({"repository": {"pullRequest": pr}})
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
        if request.path.ends_with("/statuses") || request.path.ends_with("/evaluations") {
            return (200, json!({"value": []}));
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
    assert!(rig.pass(&service).await.is_empty());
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
        .link_opened_pull_request("a".into(), pr, Source::User, true)
        .await?;
    let told = rig.pass(&service).await;
    assert_eq!(told.len(), 1);
    assert!(told[0].1.contains("say 2"));
    rig.close().await
}

fn review(id: &str, state: &str, body: &str) -> Value {
    json!({"id": id, "state": state, "body": body, "author": {"login": "rev"}})
}

/// CI on `commit`: one entry per check, `null` while it runs.
fn commits(commit: &str, conclusions: &[Option<&str>]) -> Value {
    let checks: Vec<Value> = conclusions
        .iter()
        .enumerate()
        .map(|(at, conclusion)| {
            json!({"__typename": "CheckRun", "name": format!("check {at}"),
                "status": if conclusion.is_some() { "COMPLETED" } else { "IN_PROGRESS" },
                "conclusion": conclusion, "detailsUrl": format!("https://ci.test/{at}")})
        })
        .collect();
    json!({"nodes": [{"commit": {"oid": commit,
        "statusCheckRollup": {"contexts": {"nodes": checks}}}}]})
}

const PASS: Option<&str> = Some("SUCCESS");
const FAIL: Option<&str> = Some("FAILURE");

/// A session on a GitHub pull request whose fields a test changes.
struct Story {
    rig: Rig,
    service: Arc<Service>,
    fields: Arc<Mutex<Value>>,
}

impl Story {
    async fn new(link: Link, fields: Value) -> Result<Self> {
        let rig = Rig::new(&["a"], "").await?;
        let fields = Arc::new(Mutex::new(fields));
        let (service, _) = fake(github_with(Default::default(), fields.clone())).await;
        service.links.set("a", link)?;
        Ok(Self {
            rig,
            service: Arc::new(service),
            fields,
        })
    }

    fn set(&self, key: &str, value: Value) {
        self.fields.lock().unwrap()[key] = value;
    }

    /// What one more pass tells the agent.
    async fn told(&self) -> Option<String> {
        let mut told = self.rig.pass(&self.service).await;
        assert!(told.len() <= 1);
        told.pop().map(|(_, text)| text)
    }
}

fn linked_now() -> Link {
    Link::new(GITHUB_PR.into(), Source::User, None)
}

#[tokio::test]
async fn ci_is_news_once_per_commit_when_every_check_has_ended() -> Result<()> {
    let story = Story::new(
        linked_now(),
        json!({"commits": commits("one", &[None, None])}),
    )
    .await?;
    assert_eq!(story.told().await, None, "first sight");
    story.set("commits", commits("one", &[FAIL, None]));
    assert_eq!(story.told().await, None, "one check still runs");
    let row = story.service.links.get("a").unwrap().wire().unwrap();
    assert_eq!(row["checks"]["state"], "failing", "its row says so already");
    story.set("commits", commits("one", &[FAIL, FAIL]));
    let text = story.told().await.expect("the run failed");
    assert!(text.contains("- CI failed on one: 2 of 2 checks (event ci-failed)"));
    assert!(text.contains("  > check 1 https://ci.test/1\n"));
    assert_eq!(story.told().await, None);
    // Run again for the same commit: no second word about it.
    story.set("commits", commits("one", &[None, FAIL]));
    assert_eq!(story.told().await, None);
    story.set("commits", commits("one", &[PASS, FAIL]));
    assert_eq!(story.told().await, None);
    // The next commit fails too.
    story.set("commits", commits("two", &[FAIL, PASS]));
    assert!(story.told().await.unwrap().contains("CI failed on two"));
    // A cancelled run says nothing about it.
    story.set("commits", commits("three", &[Some("CANCELLED"), PASS]));
    assert_eq!(story.told().await, None);
    story.set("commits", commits("four", &[PASS, PASS]));
    let text = story.told().await.expect("it recovered");
    assert!(text.contains("(event ci-recovered)") && text.contains("do not start new work"));
    story.set("commits", commits("five", &[PASS]));
    assert_eq!(
        story.told().await,
        None,
        "passing is news only after failing"
    );
    story.rig.close().await
}

/// A check GitHub Actions ran as the job `id`.
fn actions(checks: &[(u64, Option<&str>)]) -> Value {
    let conclusions: Vec<_> = checks.iter().map(|(_, conclusion)| *conclusion).collect();
    let mut commits = commits("one", &conclusions);
    let nodes = &mut commits["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"];
    for (at, (id, _)) in checks.iter().enumerate() {
        let url = format!("https://github.com/o/r/actions/runs/1/job/{id}");
        nodes[at]["detailsUrl"] = json!(url);
    }
    commits
}

#[tokio::test]
async fn a_failure_is_told_with_its_log_and_a_new_run_with_its_end() -> Result<()> {
    let rig = Rig::new(&["a"], "").await?;
    let first = json!({"commits": actions(&[(1, None), (2, None)])});
    let fields = Arc::new(Mutex::new(first));
    let graphql = github_with(Default::default(), fields.clone());
    let (service, seen) = fake(Arc::new(move |request: &Seen| {
        if request.path.ends_with("/logs") {
            return (200, json!({"raw": "PASSWORD=hunter\nboom\n"}));
        }
        if request.path.contains("/actions/jobs/") {
            return (
                200,
                json!({"head_sha": "one", "conclusion": "failure", "steps": []}),
            );
        }
        graphql(request)
    }))
    .await;
    service.links.set("a", linked_now())?;
    let story = Story {
        rig,
        service: Arc::new(service),
        fields,
    };
    assert_eq!(story.told().await, None, "first sight");
    story.set("commits", actions(&[(1, FAIL), (2, FAIL)]));
    let text = story.told().await.expect("both failed");
    assert!(text.contains("(event ci-log)\n  > PASSWORD=[redacted]\n  > boom\n"));
    assert!(text.contains("rerun_pull_request_check"));
    let pr = story.service.parse(GITHUB_PR, None)?;
    // Each new run ends between two looks: the first check passes now, then
    // the other fails once more.
    for (id, after) in [
        ("1", actions(&[(3, PASS), (2, FAIL)])),
        ("2", actions(&[(3, PASS), (4, FAIL)])),
    ] {
        story.service.rerun(&pr, Some(id)).await?;
        assert_eq!(story.told().await, None, "not before it ran");
        story.set("commits", after);
        let text = story.told().await.expect("the run ended");
        assert!(text.contains("CI failed on one: 1 of 2 checks"), "{text}");
        assert_eq!(story.told().await, None);
    }
    let logs = |seen: &Seen| seen.path.ends_with("/logs");
    let read = seen.lock().unwrap().iter().filter(|s| logs(s)).count();
    assert_eq!(read, 4, "no log is read for old news");
    story.rig.close().await
}

#[tokio::test]
async fn new_conflicts_are_news_until_they_are_resolved() -> Result<()> {
    let story = Story::new(linked_now(), json!({"mergeable": "MERGEABLE"})).await?;
    assert_eq!(story.told().await, None);
    // Not worked out yet: neither news nor forgotten.
    story.set("mergeable", json!("UNKNOWN"));
    assert_eq!(story.told().await, None);
    story.set("mergeable", json!("CONFLICTING"));
    let text = story.told().await.expect("it conflicts now");
    assert!(text.contains("(event conflicts)"), "{text}");
    assert!(text.contains("resolve the conflicts"), "{text}");
    assert_eq!(story.told().await, None, "once");
    story.set("mergeable", json!("MERGEABLE"));
    assert_eq!(story.told().await, None);
    story.set("mergeable", json!("CONFLICTING"));
    assert!(story.told().await.is_some(), "it conflicts again");
    story.rig.close().await?;

    // There before the link: not news.
    let story = Story::new(linked_now(), json!({"mergeable": "CONFLICTING"})).await?;
    assert_eq!(story.told().await, None);
    assert_eq!(story.told().await, None);
    story.rig.close().await
}

#[tokio::test]
async fn a_failure_from_before_the_link_is_not_news_nor_is_its_end() -> Result<()> {
    let story = Story::new(linked_now(), json!({"commits": commits("one", &[FAIL])})).await?;
    assert_eq!(story.told().await, None);
    // Comments told in between do not make it one.
    story.set("reviews", json!({"nodes": [review("R1", "APPROVED", "")]}));
    story.set("commits", commits("two", &[PASS]));
    assert_eq!(story.told().await, None);
    story.set("commits", commits("three", &[FAIL]));
    assert!(story.told().await.is_some());
    story.rig.close().await
}

#[tokio::test]
async fn submitted_reviews_are_news_and_empty_ones_only_with_a_verdict() -> Result<()> {
    let old = review("R0", "CHANGES_REQUESTED", "Old");
    let story = Story::new(linked_now(), json!({"reviews": {"nodes": [old.clone()]}})).await?;
    assert_eq!(story.told().await, None);
    let with = |more: &[Value]| {
        let mut nodes = vec![old.clone()];
        nodes.extend_from_slice(more);
        json!({"nodes": nodes})
    };
    // What a reply on a thread leaves, the viewer's unsent review, and one
    // already withdrawn.
    let quiet = [
        review("R1", "COMMENTED", ""),
        review("R2", "PENDING", "draft"),
        review("R3", "DISMISSED", "never mind"),
    ];
    story.set("reviews", with(&quiet));
    assert_eq!(story.told().await, None);
    let loud = [
        review("R4", "COMMENTED", "See the summary"),
        review("R5", "CHANGES_REQUESTED", "Split it\nplease"),
        review("R6", "APPROVED", ""),
    ];
    story.set("reviews", with(&loud));
    let text = story.told().await.unwrap();
    assert!(text.contains("(3 new)") && !text.contains("Old"), "{text}");
    assert!(text.contains("- Reviewed by rev (event reviewed)\n  > See the summary\n"));
    assert!(text.contains("  > Split it\n  > please\n"));
    assert!(text.contains("- Approved by rev (event approved)\n"));
    assert_eq!(story.told().await, None);
    story.rig.close().await
}

#[tokio::test]
async fn the_end_is_told_once_and_waits_for_an_idle_agent() -> Result<()> {
    let story = Story::new(linked_now(), json!({})).await?;
    assert_eq!(story.told().await, None);
    let mode = |mode: &str| {
        story
            .rig
            .sessions
            .rows
            .write()
            .unwrap()
            .get_mut("a")
            .unwrap()["mode"] = json!(mode);
    };
    let every = || {
        let adapter = PullRequests::new(&story.rig.sessions, story.service.clone());
        adapter.watched(&["a".to_owned()])[0].every
    };
    mode("responding");
    story.set("state", json!("MERGED"));
    // A failure on it is nobody's to fix any more.
    story.set("commits", commits("one", &[FAIL]));
    assert_eq!(story.told().await, None);
    assert_eq!(every(), READ_EVERY, "still to be told");
    mode("input");
    let text = story.told().await.unwrap();
    assert!(text.contains("- Merged (event merged)") && text.contains("(1 new)"));
    let merged = story.service.links.merged();
    assert_eq!(merged.len(), 1, "to move to Done: {merged:?}");
    assert!(text.ends_with("do not start new work because of it."));
    assert_eq!(story.told().await, None);
    assert_eq!(every(), SETTLED_EVERY);
    // Closed, reopened, closed again: each close is its own.
    story.set("state", json!("OPEN"));
    assert_eq!(story.told().await, None);
    story.set("state", json!("CLOSED"));
    assert!(story.told().await.unwrap().contains("(event closed)"));
    story.rig.close().await
}

/// `pr-links.json` as 0.171.0 left it: its comments are known, and what it
/// never recorded starts from what is there now.
#[tokio::test]
async fn a_reviewer_hears_only_of_new_commits_and_the_end() -> Result<()> {
    use crate::services::workspace::pull_requests::links::Role;
    let details = serde_json::from_value(json!({"provider": "github", "url": GITHUB_PR,
        "repo": "o/r", "number": 3, "title": "Add login", "state": "open",
        "sourceBranch": "feature/login", "targetBranch": "main", "author": "dj"}))?;
    let story = Story::new(
        Link::review(GITHUB_PR.into(), Source::User, details, "one"),
        json!({"headRefOid": "one", "commits": commits("one", &[PASS])}),
    )
    .await?;
    assert_eq!(story.told().await, None, "the commit it was started at");
    // What an author would have to act on.
    story.set("commits", commits("one", &[FAIL]));
    story.set(
        "reviews",
        json!({"nodes": [review("R1", "CHANGES_REQUESTED", "Rework this")]}),
    );
    assert_eq!(story.told().await, None);
    let row = story.service.links.get("a").unwrap().wire().unwrap();
    assert_eq!(row["role"], "review");
    assert_eq!(row["checks"]["state"], "failing", "its row still shows it");

    story.set("headRefOid", json!("two"));
    let text = story.told().await.expect("new commits");
    assert!(text.contains("(event pushed)"), "{text}");
    assert!(!text.contains("Rework") && !text.contains("CI"), "{text}");
    assert_eq!(story.told().await, None);
    story.set("state", json!("MERGED"));
    let text = story.told().await.expect("the end");
    assert!(text.contains("(event merged)"), "{text}");
    assert_eq!(story.told().await, None);
    assert_eq!(story.service.links.get("a").unwrap().role, Role::Review);
    story.rig.close().await
}

#[tokio::test]
async fn an_older_file_announces_no_old_reviews_failures_or_merges() -> Result<()> {
    for state in ["OPEN", "MERGED"] {
        let story = Story::new(
            linked_now(),
            json!({"state": state, "commits": commits("one", &[FAIL]),
                "reviews": {"nodes": [review("R1", "CHANGES_REQUESTED", "Old")]}}),
        )
        .await?;
        let path = story.rig.dir.path().join("pr-links.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({"sessions": {"a": {
                "url": GITHUB_PR, "source": "user", "linkedAt": 1, "checkedAt": 2,
                "seen": ["C1"], "unresolved": 0,
                "pullRequest": {"provider": "github", "url": GITHUB_PR, "repo": "o/r",
                    "number": 3, "title": "T", "state": "open", "sourceBranch": "f",
                    "targetBranch": "main", "author": "dj"}}}}))?,
        )?;
        story
            .service
            .links
            .set("a", Links::open(path).get("a").unwrap())?;
        assert_eq!(story.told().await, None, "{state}");
        story.set(
            "reviews",
            json!({"nodes": [review("R1", "CHANGES_REQUESTED", "Old"), review("R2", "APPROVED", "")]}),
        );
        assert!(story.told().await.unwrap().contains("Approved by rev"));
        story.rig.close().await?;
    }
    Ok(())
}

/// A part that could not be read at first is a baseline when it first can.
#[tokio::test]
async fn reviews_that_become_readable_later_are_not_news() -> Result<()> {
    let story = Story::new(linked_now(), json!({"reviews": null, "commits": null})).await?;
    assert_eq!(story.told().await, None);
    let link = story.service.links.get("a").unwrap();
    assert_eq!(link.told.state, Some(State::Open));
    assert!(link.told.reviews.is_none() && link.told.ci.is_none());
    story.set("reviews", json!({"nodes": [review("R1", "APPROVED", "")]}));
    story.set("commits", commits("one", &[FAIL]));
    assert_eq!(story.told().await, None);
    story.rig.close().await
}

#[tokio::test]
async fn what_was_not_delivered_is_told_again_even_after_a_refresh() -> Result<()> {
    let story = Story::new(linked_now(), json!({"commits": commits("zero", &[PASS])})).await?;
    story.told().await;
    story.set("commits", commits("one", &[FAIL]));
    let link = story.service.links.get("a").unwrap();
    // The page's Refresh stores newer details; the agent has not heard them.
    let pr = story.service.parse(GITHUB_PR, None)?;
    let details = story.service.pull_request(&pr).await?;
    assert_eq!(story.service.links.refresh(&pr, &details)?, ["a"]);
    assert!(story.service.links.refresh(&pr, &details)?.is_empty());
    let refreshed = story.service.links.get("a").unwrap();
    assert_eq!(refreshed.told, link.told);
    assert_eq!(refreshed.wire().unwrap()["checks"]["failed"], 1);
    assert!(story.told().await.unwrap().contains("CI failed"));
    story.rig.close().await
}

#[tokio::test]
async fn an_enterprise_link_is_read_and_told() -> Result<()> {
    let url = "https://git.example.com/o/r/pull/3";
    let story = Story::new(
        Link::new(url.into(), Source::User, None),
        json!({"url": url}),
    )
    .await?;
    assert_eq!(story.told().await, None);
    let link = story.service.links.get("a").unwrap();
    assert_eq!(link.pull_request.unwrap().title, "Add login");
    story.set("state", json!("MERGED"));
    assert!(story.told().await.unwrap().contains(url));
    story.rig.close().await
}

/// A vote taken back on a push and cast again is a new approval.
#[tokio::test]
async fn an_azure_vote_is_news_each_time_it_is_cast() -> Result<()> {
    let rig = Rig::new(&["a"], "").await?;
    let vote = Arc::new(Mutex::new(0));
    let cast = vote.clone();
    let (service, _) = fake(Arc::new(move |request: &Seen| {
        if request.path.ends_with("/pullrequests/31") {
            let vote = *cast.lock().unwrap();
            return (
                200,
                json!({"pullRequestId": 31, "status": "active", "reviewers": [
                    {"id": "u1", "displayName": "Jo Smith", "vote": vote}]}),
            );
        }
        (200, json!({"value": []}))
    }))
    .await;
    let service = Arc::new(service);
    service
        .links
        .set("a", Link::new(AZURE_PR.into(), Source::User, None))?;
    assert!(rig.pass(&service).await.is_empty());
    for (next, expected) in [
        (10, Some("Approved by Jo Smith")),
        (10, None),
        (0, None),
        (10, Some("Approved by Jo Smith")),
        (-5, Some("Changes requested by Jo Smith")),
    ] {
        *vote.lock().unwrap() = next;
        let told = rig.pass(&service).await;
        assert_eq!(told.first().is_some(), expected.is_some(), "{next}");
        if let Some(expected) = expected {
            assert!(told[0].1.contains(expected));
        }
    }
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
    let watch = tokio::spawn(
        rig.sessions
            .clone()
            .run_link_watch(None, Default::default()),
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!watch.is_finished());
    watch.abort();
    rig.close().await
}

/// A repository on `branch`, whose remote is the stand-in's.
fn on_branch(branch: &str) -> Result<tempfile::TempDir> {
    let repo = tempfile::tempdir()?;
    git(repo.path(), &["init", "-q", "-b", branch]);
    git(
        repo.path(),
        &["remote", "add", "origin", "git@github.com:o/r.git"],
    );
    Ok(repo)
}

impl Rig {
    fn change(&self, session: &str, key: &str, value: Value) {
        self.sessions
            .rows
            .write()
            .unwrap()
            .get_mut(session)
            .unwrap()[key] = value;
    }
}

const BEGAN: &str = "2026-12-01T10:00:00Z";
const BEFORE: &str = "2026-12-01T09:59:00Z";
const AFTER: &str = "2026-12-01T10:20:00Z";

/// What went wrong before the first read of a pull request made during the
/// session is told; on an older one, or one a person linked, it is not.
#[tokio::test]
async fn trouble_before_the_first_read_of_a_new_pull_request_is_news() -> Result<()> {
    let repo = on_branch("feature/login")?;
    let cwd = repo.path().to_str().unwrap();
    let trouble = |created: &str| {
        json!({"createdAt": created, "mergeable": "CONFLICTING",
            "commits": commits("one", &[FAIL, PASS]),
            "reviews": {"nodes": [review("R1", "CHANGES_REQUESTED", "Split it")]}})
    };
    for (source, created, told) in [
        (Source::Branch, AFTER, true),
        (Source::Branch, BEFORE, false),
        (Source::Agent, AFTER, true),
        (Source::Agent, BEFORE, false),
        (Source::User, AFTER, false),
    ] {
        let rig = Rig::new(&["a"], cwd).await?;
        rig.change("a", "started_at", json!(BEGAN));
        let discussion: Discussion = Arc::new(Mutex::new(vec![(1, vec![1])]));
        let (service, _) = fake(github_with(
            discussion,
            Arc::new(Mutex::new(trouble(created))),
        ))
        .await;
        let service = Arc::new(service);
        if source == Source::Branch {
            let mut adapter = PullRequests::new(&rig.sessions, service.clone());
            adapter.auto_link().await;
        } else {
            service
                .links
                .set("a", Link::new(GITHUB_PR.into(), source, None))?;
        }
        let first = rig.pass(&service).await;
        assert_eq!(first.len(), usize::from(told), "{source:?} {created}");
        if told {
            let text = &first[0].1;
            for part in [
                "(event ci-failed)",
                "(event conflicts)",
                "(event changes-requested)",
                "say 1",
            ] {
                assert!(text.contains(part), "{part}: {text}");
            }
        }
        let row = service.links.get("a").unwrap().wire().unwrap();
        assert_eq!(row["duringSession"] == true, told);
        assert!(rig.pass(&service).await.is_empty(), "once");
        rig.close().await?;
    }
    Ok(())
}

/// Checks still running at the first read are told when they fail, and the
/// pull request the app opened counts as the session's whoever asked for it.
#[tokio::test]
async fn a_pull_request_opened_here_is_the_sessions_own() -> Result<()> {
    let mut rig = Rig::new(&["a"], "").await?;
    rig.change("a", "started_at", json!(BEGAN));
    let fields = Arc::new(Mutex::new(
        json!({"createdAt": AFTER, "commits": commits("one", &[FAIL])}),
    ));
    let (service, _) = fake(github_with(Default::default(), fields)).await;
    let service = Arc::new(service);
    Arc::get_mut(&mut rig.sessions).unwrap().pull_requests = Some(service.clone());
    let pr = service
        .pull_request(&service.parse(GITHUB_PR, None)?)
        .await?;
    rig.sessions
        .link_opened_pull_request("a".into(), pr, Source::User, true)
        .await?;
    let told = rig.pass(&service).await;
    assert!(told[0].1.contains("(event ci-failed)"));
    rig.close().await
}

/// The branch is looked up again once a turn ends, without waiting for the
/// next round, but not for every one of a burst of short turns.
#[tokio::test]
async fn a_turn_that_ended_looks_its_branch_up_again() -> Result<()> {
    let repo = on_branch("feature/login")?;
    let rig = Rig::new(&["a"], repo.path().to_str().unwrap()).await?;
    let (service, requests) = fake(Arc::new(|_: &Seen| {
        (
            200,
            json!({"data": {"repository": {"pullRequests": {"nodes": []}}}}),
        )
    }))
    .await;
    let mut adapter = PullRequests::new(&rig.sessions, Arc::new(service));
    let later = async |seconds| {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::time::resume();
    };
    let lookups = || count(&requests, "pullRequests(");
    let turn = BTreeSet::from(["a".to_owned()]);
    adapter.auto_link().await;
    assert_eq!(lookups(), 1);
    adapter.turns_ended(&turn);
    adapter.auto_link().await;
    assert_eq!(lookups(), 1, "just looked");
    later(30).await;
    adapter.auto_link().await;
    assert_eq!(lookups(), 2, "the turn was not forgotten");
    later(30).await;
    adapter.auto_link().await;
    assert_eq!(lookups(), 2, "no turn since");
    adapter.turns_ended(&turn);
    adapter.auto_link().await;
    assert_eq!(lookups(), 3);
    rig.close().await
}

/// The engine's updates say when a turn ended.
#[tokio::test]
async fn the_end_of_a_turn_is_noticed() -> Result<()> {
    let mut rig = Rig::new(&[], "").await?;
    let (service, _) = fake(github(Default::default())).await;
    Arc::get_mut(&mut rig.sessions).unwrap().pull_requests = Some(Arc::new(service));
    let mut history = super::super::DeferredHistory::new(None);
    for (event, ended) in [
        ("SessionStart", false),
        ("UserPromptSubmit", false),
        ("Stop", true),
        ("Notification", false),
    ] {
        rig.hook(event, "a").await?;
        let changed = super::super::Changed {
            id: "a".into(),
            started: false,
            worked: false,
        };
        rig.sessions.refresh(&changed, &mut history).await?;
        assert_eq!(
            rig.sessions.turn_ends.take().contains("a"),
            ended,
            "{event}"
        );
    }
    rig.close().await
}

/// Once its pull request has ended and the agent knows, the session gets the
/// next one its branch has open, whoever chose the first.
#[tokio::test]
async fn the_next_pull_request_follows_one_that_ended() -> Result<()> {
    let repo = on_branch("feature/next")?;
    let first = "https://github.com/o/r/pull/2";
    let details = |state: &str| -> PullRequest {
        serde_json::from_value(json!({"provider": "github", "url": first,
            "repo": "o/r", "number": 2, "title": "First", "state": state,
            "sourceBranch": "feature/first", "targetBranch": "main", "author": "dj"}))
        .unwrap()
    };
    let link = |state: &str, told: bool| {
        let mut link = Link::new(first.into(), Source::User, Some(details(state)));
        link.checked_at = Some(1);
        link.told.state = Some(if told {
            details(state).state
        } else {
            State::Open
        });
        link
    };
    let rig = Rig::new(
        &["merged", "untold", "open", "reviewer"],
        repo.path().to_str().unwrap(),
    )
    .await?;
    let (service, _) = fake(github(Default::default())).await;
    let service = Arc::new(service);
    service.links.set("merged", link("merged", true))?;
    service.links.set("untold", link("merged", false))?;
    service.links.set("open", link("open", true))?;
    let mut review = link("merged", true);
    review.role = Role::Review;
    service.links.set("reviewer", review)?;
    let mut adapter = PullRequests::new(&rig.sessions, service.clone());
    adapter.auto_link().await;
    let url = |id: &str| service.links.get(id).unwrap().url.unwrap();
    assert_eq!(url("merged"), GITHUB_PR);
    assert_eq!(service.links.get("merged").unwrap().source, Source::Branch);
    for kept in ["untold", "open", "reviewer"] {
        assert_eq!(url(kept), first, "{kept}");
    }
    rig.close().await
}

/// An agent may name its next pull request once the one the user chose has
/// ended, and not before.
#[tokio::test]
async fn an_agent_moves_on_from_the_users_ended_choice() -> Result<()> {
    let mut rig = Rig::new(&["a"], "").await?;
    let (service, _) = fake(github(Default::default())).await;
    let service = Arc::new(service);
    Arc::get_mut(&mut rig.sessions).unwrap().pull_requests = Some(service.clone());
    for (state, moved) in [("open", false), ("merged", true)] {
        let first = "https://github.com/o/r/pull/2";
        let details = serde_json::from_value(json!({"provider": "github", "url": first,
            "repo": "o/r", "number": 2, "title": "First", "state": state,
            "sourceBranch": "f", "targetBranch": "main", "author": "dj"}))?;
        service
            .links
            .set("a", Link::new(first.into(), Source::User, Some(details)))?;
        let params =
            super::super::pull_requests::LinkPullRequest::new("a", GITHUB_PR, Source::Agent);
        let answer = rig.sessions.clone().link_pull_request(params).await?;
        assert_eq!(answer["ok"], moved, "{state}: {answer}");
    }
    rig.close().await
}

/// A session that ended, archived or not, still shows how its pull request
/// went; nobody is told, and a finished one is left alone.
#[tokio::test]
async fn an_ended_sessions_pull_request_is_still_followed() -> Result<()> {
    let story = Story::new(linked_now(), json!({})).await?;
    assert_eq!(story.told().await, None);
    story.rig.change("a", "mode", json!("stopped"));
    story.rig.change("a", "status", json!("ended"));
    let adapter = PullRequests::new(&story.rig.sessions, story.service.clone());
    let watched = || adapter.watched(&story.rig.live());
    assert_eq!(watched()[0].every, SETTLED_EVERY);
    story.set("state", json!("MERGED"));
    assert_eq!(story.told().await, None);
    let row = story.service.links.get("a").unwrap().wire().unwrap();
    assert_eq!(row["state"], "merged");
    assert!(watched().is_empty());
    story.rig.close().await
}
