//! A run lasts as long as its agent works. After a launch the scheduler reads
//! the session's row until its turn is over, so the run's status is what the
//! agent did, not that it started.
//!
//! Rows are read again every few seconds rather than followed by events: the
//! turn's end stays on the row (`lastTurn`), so nothing is missed, and a hub
//! that restarts goes on from `jobs-state.json` the same way.
use super::*;
use workspacer_kernel::turn::{TurnEnd, TurnOutcome};
use workspacer_kernel::{SessionMode, methods};

/// How often the sessions of open runs are read.
pub(super) const FOLLOW_EVERY: Duration = Duration::from_secs(3);
/// One read of a row, a queue or a conversation.
const READ_BUDGET: Duration = Duration::from_secs(10);
/// How long a turn must have been over before it counts: a message waiting in
/// the queue, or a finished worker's report, starts the next one.
const SETTLE_MS: i64 = 4_000;
/// A session this long unanswered for is gone.
const GONE_MS: i64 = 2 * 60_000;
/// A linked machine is given longer: it sleeps, or its network drops.
const PEER_GONE_MS: i64 = 24 * 60 * 60_000;
/// A provider switch ends a session at work before the next one starts.
const SWITCH_MS: i64 = 30_000;
/// How long an agent has to begin its first turn.
const BEGIN_MS: i64 = 15 * 60_000;

/// A run whose agent is at work, as `jobs-state.json` keeps it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Followed {
    pub started_at: i64,
    /// The session, once it is known. A hub that stopped during the launch
    /// finds it by its `jobId`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub session: String,
    /// The linked machine it runs on; empty for this one.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub peer: String,
    /// The queue item that starts it, until the session is known.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub item: String,
    /// It waits for the user: `approval` or `question`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub waits: String,
    /// Since when it does, with this request (`asks`): it may have worked
    /// between two of them, which no look saw.
    #[serde(skip_serializing_if = "is_zero")]
    pub waits_since: i64,
    #[serde(skip)]
    pub asks: String,
    /// Since when nothing answers for it.
    #[serde(skip_serializing_if = "is_zero")]
    pub missing_since: i64,
    /// Since when its session is over with the work cut short.
    #[serde(skip_serializing_if = "is_zero")]
    pub over_since: i64,
}

impl Followed {
    /// The id clients open it by.
    pub fn session_key(&self) -> String {
        match (self.session.as_str(), self.peer.as_str()) {
            ("", _) => String::new(),
            (id, "") => id.into(),
            (id, peer) => format!("hub:{peer}/{id}"),
        }
    }
    /// Why the next run is skipped.
    pub fn busy(&self) -> &'static str {
        if self.waits.is_empty() {
            "the last run is still working"
        } else {
            "the last run is still waiting for you"
        }
    }
    /// The open run as `jobs.list` shows it.
    pub fn run(&self, job_id: &str) -> Value {
        let status = if self.waits.is_empty() {
            "running"
        } else {
            "waiting"
        };
        let mut run = json!({"jobId":job_id,"startedAt":self.started_at,"status":status});
        if !self.waits.is_empty() {
            run["waits"] = json!(self.waits);
        }
        if !self.session.is_empty() {
            run["sessionId"] = json!(self.session_key());
        }
        run
    }
}

/// What a read says about a run.
#[derive(Debug, PartialEq)]
enum Look {
    Working,
    /// `approval` or `question`.
    Waits(&'static str),
    /// Its turn is over.
    Over(TurnEnd),
    /// It ended without a turn that says how.
    Failed(String),
}

/// How a run ended.
struct End {
    ok: bool,
    detail: String,
    /// The user ended it, so a notification says nothing new.
    quiet: bool,
}
impl End {
    fn failed(detail: impl Into<String>) -> Self {
        Self {
            ok: false,
            detail: detail.into(),
            quiet: false,
        }
    }
}

/// The session itself is over, not only its turn.
fn over(row: &Value) -> bool {
    row["mode"].as_str().map(SessionMode::from_wire) == Some(SessionMode::Stopped)
        || row["status"] == "ended"
}

/// Read a session's row for the run that started at `started`.
fn look(row: &Value, started: i64, now: i64) -> Look {
    let turn = TurnEnd::deserialize(&row["lastTurn"])
        .ok()
        .filter(|turn| turn.at >= started);
    let mode = row["mode"].as_str().map(SessionMode::from_wire);
    if over(row) {
        if let Some(why) = row["startFailed"].as_str().filter(|why| !why.is_empty()) {
            return Look::Failed(format!("the agent did not start: {why}"));
        }
        return match turn {
            Some(turn) => Look::Over(turn),
            None => Look::Failed("its session ended before it finished".into()),
        };
    }
    match mode {
        Some(SessionMode::Approval) => Look::Waits("approval"),
        Some(SessionMode::Question) => Look::Waits("question"),
        Some(SessionMode::Input) if row["starting"] != true => match turn {
            // The hub goes on with it at the reset.
            Some(turn) if turn.outcome == TurnOutcome::Limit && row["continuesAt"].is_i64() => {
                Look::Working
            }
            Some(turn) if now - turn.at < SETTLE_MS => Look::Working,
            Some(turn) => Look::Over(turn),
            None if now - started > BEGIN_MS => Look::Failed("its agent never began".into()),
            None => Look::Working,
        },
        _ => Look::Working,
    }
}

/// `method` on the machine the run is on.
async fn read(client: &impl Runner, peer: &str, method: &str, params: Value) -> Result<Value> {
    tokio::time::timeout(READ_BUDGET, client.invoke_on(peer, method, params))
        .await
        .map_err(|_| anyhow!("no answer in time"))?
}

fn rows(list: &Value) -> &[Value] {
    list.as_array().map_or(&[], Vec::as_slice)
}

/// The agent's last words, for the run's output.
pub(super) async fn last_reply(client: &impl Runner, run: &Followed) -> Option<String> {
    let read = read(
        client,
        &run.peer,
        methods::SESSIONS_CONVERSATION,
        json!({"sessionId":run.session}),
    )
    .await
    .ok()?;
    crate::mcp::conversation::reduce(read, true, true, None)["lastMessage"]
        .as_str()
        .map(str::to_owned)
}

impl Followed {
    /// Look at it once. `Some` once it ended.
    async fn step(&mut self, job_id: &str, client: &impl Runner, now: i64) -> Option<End> {
        if self.session.is_empty()
            && let Some(end) = self.find(job_id, client, now).await
        {
            return Some(end);
        }
        if self.session.is_empty() {
            return None;
        }
        let row = read(
            client,
            &self.peer,
            methods::SESSIONS_SNAPSHOT,
            json!({"sessionId":self.session}),
        )
        .await
        .ok()
        .filter(Value::is_object);
        let Some(row) = row else {
            return self.missing(now, "its session was deleted before it finished");
        };
        self.missing_since = 0;
        self.waits.clear();
        let turn = match look(&row, self.started_at, now) {
            Look::Working => {
                self.waits_since = 0;
                return None;
            }
            Look::Waits(what) => {
                self.waits = what.into();
                let asks = json!([
                    row["pendingRequestId"],
                    row["pendingApproval"],
                    row["pendingQuestions"]
                ]);
                let asks = asks.to_string();
                if self.waits_since == 0 || self.asks != asks {
                    self.waits_since = now;
                    self.asks = asks;
                }
                return None;
            }
            Look::Over(turn) => Some(turn),
            Look::Failed(why) => {
                if self.moved(client).await || self.may_move(&row, now) {
                    return None;
                }
                return Some(End::failed(why));
            }
        }?;
        let list = read(client, &self.peer, methods::SESSIONS_SNAPSHOTS, json!({}))
            .await
            .unwrap_or_default();
        // Its agents' results start its next turn.
        if crate::services::sessions::sidebar::agents_working(&self.session, rows(&list)) {
            return None;
        }
        // Ending an agent at work reads as stopped or cut off.
        let cut_short = matches!(
            turn.outcome,
            TurnOutcome::Stopped | TurnOutcome::Interrupted
        );
        if turn.outcome != TurnOutcome::Finished && self.moved_in(&list)
            || cut_short && self.may_move(&row, now)
        {
            return None;
        }
        Some(match turn.outcome {
            TurnOutcome::Finished => End {
                ok: true,
                detail: last_reply(client, self)
                    .await
                    .unwrap_or_else(|| "The agent finished without a reply.".into()),
                quiet: false,
            },
            outcome => End {
                quiet: outcome == TurnOutcome::Stopped,
                ..End::failed(turn.why())
            },
        })
    }

    /// The session goes on under another id: its provider was switched.
    async fn moved(&mut self, client: &impl Runner) -> bool {
        match read(client, &self.peer, methods::SESSIONS_SNAPSHOTS, json!({})).await {
            Ok(list) => self.moved_in(&list),
            Err(_) => false,
        }
    }
    /// Whether an ended session may still go on under another id.
    fn may_move(&mut self, row: &Value, now: i64) -> bool {
        if !over(row)
            || row["startFailed"]
                .as_str()
                .is_some_and(|why| !why.is_empty())
        {
            return false;
        }
        if self.over_since == 0 {
            self.over_since = now;
        }
        now - self.over_since < SWITCH_MS
    }
    fn moved_in(&mut self, list: &Value) -> bool {
        let next = rows(list)
            .iter()
            .find(|row| row["continuesFrom"] == self.session.as_str())
            .and_then(|row| row["sessionId"].as_str());
        let Some(next) = next else { return false };
        self.session = next.to_owned();
        self.over_since = 0;
        true
    }

    /// Nothing answers for it; `why` once that has lasted.
    fn missing(&mut self, now: i64, why: &str) -> Option<End> {
        if self.missing_since == 0 {
            self.missing_since = now;
        }
        let patience = if self.peer.is_empty() {
            GONE_MS
        } else {
            PEER_GONE_MS
        };
        (now - self.missing_since > patience).then(|| End::failed(why))
    }

    /// Learn which session the run is: from its queue item, or by the job's
    /// id when the hub stopped during the launch.
    async fn find(&mut self, job_id: &str, client: &impl Runner, now: i64) -> Option<End> {
        if self.item.is_empty() {
            let list = read(client, &self.peer, methods::SESSIONS_SNAPSHOTS, json!({}))
                .await
                .unwrap_or_default();
            let started = |row: &Value| {
                let at = [&row["started_at"], &row["startedAt"]];
                at.into_iter().find_map(|at| {
                    at.as_i64().or_else(|| {
                        let at = DateTime::parse_from_rfc3339(at.as_str()?).ok()?;
                        Some(at.timestamp_millis())
                    })
                })
            };
            let own = rows(&list).iter().find(|row| {
                row["jobId"] == job_id && started(row).is_some_and(|at| at >= self.started_at)
            });
            return match own.and_then(|row| row["sessionId"].as_str()) {
                Some(id) => {
                    self.session = id.into();
                    self.missing_since = 0;
                    None
                }
                None => self.missing(now, INTERRUPTED),
            };
        }
        let list = read(client, &self.peer, methods::QUEUE_LIST, json!({}))
            .await
            .unwrap_or_default();
        let Some(item) = rows(&list["items"])
            .iter()
            .find(|item| item["id"] == self.item.as_str())
        else {
            return self.missing(now, "its queued work can no longer be found");
        };
        self.missing_since = 0;
        if let Some(id) = item["sessionId"].as_str().filter(|id| !id.is_empty()) {
            self.session = id.into();
            return None;
        }
        let detail = item["detail"].as_str().unwrap_or("").to_owned();
        match item["state"].as_str() {
            Some("done") => Some(End {
                ok: true,
                detail,
                quiet: false,
            }),
            Some("failed" | "unknown") => Some(End::failed(detail)),
            Some("cancelled") => Some(End {
                quiet: true,
                ..End::failed("its queued work was cancelled")
            }),
            _ => None,
        }
    }
}

/// What a run the hub's own stop cut short says.
pub(super) const INTERRUPTED: &str = "interrupted: the hub stopped before this run finished";

impl Service {
    /// Look at every open run once.
    pub(super) async fn follow(self: &Arc<Self>, client: &impl Runner, now: i64) {
        let open = self.state.lock().unwrap().following.clone();
        for (job_id, before) in open {
            let mut run = before.clone();
            let end = run.step(&job_id, client, now).await;
            if end.is_none() && run == before {
                continue;
            }
            let service = self.clone();
            // Both files are written under the lock.
            let failed = tokio::task::spawn_blocking(move || {
                service.followed(&job_id, &before, run, end, now)
            })
            .await
            .ok()
            .flatten();
            if let Some((job, detail)) = failed {
                self.notify_failed(&job, &detail).await;
            }
        }
    }

    /// Take a look's result in. Returns a failure to tell the user about.
    fn followed(
        &self,
        job_id: &str,
        before: &Followed,
        run: Followed,
        end: Option<End>,
        now: i64,
    ) -> Option<(Job, String)> {
        let mut state = self.state.lock().unwrap();
        // Removed meanwhile, or a newer run.
        if state.following.get(job_id)?.started_at != before.started_at {
            return None;
        }
        let Some(end) = end else {
            let shown = before.run(job_id) != run.run(job_id);
            state.following.insert(job_id.into(), run);
            self.save_timing(&mut state);
            if shown {
                self.changed();
            }
            return None;
        };
        state.following.remove(job_id);
        state.running.remove(job_id);
        let job = state.jobs.iter().find(|job| job.id == job_id).cloned();
        let detail = head(&end.detail, 2000);
        if job.is_some() {
            self.record(
                &mut state,
                Run {
                    job_id: job_id.into(),
                    started_at: run.started_at,
                    finished_at: now,
                    status: if end.ok { "ok" } else { "error" }.into(),
                    detail: detail.clone(),
                    session_id: run.session_key(),
                },
            );
        }
        self.save_timing(&mut state);
        job.filter(|_| !end.ok && !end.quiet)
            .map(|job| (job, detail))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Options;

    /// A hub's sessions and queue, as the follower reads them.
    #[derive(Default)]
    struct World {
        rows: Mutex<Vec<Value>>,
        queue: Mutex<Vec<Value>>,
        away: std::sync::atomic::AtomicBool,
    }
    impl World {
        fn set(&self, row: Value) {
            let mut rows = self.rows.lock().unwrap();
            rows.retain(|old| old["sessionId"] != row["sessionId"]);
            rows.push(row);
        }
    }
    impl Runner for World {
        fn invoke<'a>(&'a self, method: &'a str, params: Value) -> BoxFuture<'a, Result<Value>> {
            Box::pin(async move {
                if self.away.load(std::sync::atomic::Ordering::Relaxed) {
                    bail!("away");
                }
                match method {
                    methods::SESSIONS_SNAPSHOT => self
                        .rows
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|row| row["sessionId"] == params["sessionId"])
                        .cloned()
                        .ok_or_else(|| anyhow!("no such session")),
                    methods::SESSIONS_SNAPSHOTS => Ok(json!(*self.rows.lock().unwrap())),
                    methods::QUEUE_LIST => Ok(json!({"items":*self.queue.lock().unwrap()})),
                    methods::SESSIONS_CONVERSATION => Ok(json!({"seq":2,"items":[
                        {"kind":"user_message","text":"Tidy"},
                        {"kind":"assistant_text","text":"All tidy."}]})),
                    "launch.spawn" => Ok(json!({"sessionId":"s1","messageQueued":true})),
                    _ => Ok(json!({})),
                }
            })
        }
        fn shell<'a>(&'a self, _: &'a Value) -> BoxFuture<'a, Result<(String, bool)>> {
            Box::pin(async { Ok((String::new(), true)) })
        }
        fn submit(&self, _: Value) -> BoxFuture<'_, Result<(String, String)>> {
            Box::pin(async { Ok(("local".into(), "q1".into())) })
        }
    }

    #[tokio::test]
    async fn a_wait_counts_from_the_request_that_is_open_now() {
        let world = World::default();
        let mut run = Followed {
            started_at: 1,
            session: "s1".into(),
            ..Default::default()
        };
        let mut since = async |now: i64, mode: &str, request: &str| {
            world.set(json!({"sessionId":"s1","mode":mode,"pendingRequestId":request}));
            assert!(run.step("tidy", &world, now).await.is_none());
            run.waits_since
        };
        assert_eq!(since(1_000, "approval", "a").await, 1_000);
        assert_eq!(since(4_000, "approval", "a").await, 1_000);
        // The user allowed the first, and the next was asked at once.
        assert_eq!(since(90_000, "approval", "b").await, 90_000);
        assert_eq!(since(93_000, "responding", "").await, 0);
    }

    struct Fixture {
        directory: tempfile::TempDir,
        hub: crate::Hub,
        world: World,
    }
    impl Fixture {
        async fn new(host: &str) -> Self {
            let directory = tempfile::tempdir().unwrap();
            std::fs::write(
                directory.path().join("jobs.json"),
                json!({"jobs":[{"id":"tidy","name":"Tidy","enabled":true,"host":host,
                    "createdAt":1,"updatedAt":1,
                    "trigger":{"kind":"interval","everyMinutes":60},
                    "action":{"kind":"spawn","spawn":{"cwd":"/w","prompt":"Tidy"}}}]})
                .to_string(),
            )
            .unwrap();
            let hub = crate::Hub::start(Options::default()).unwrap();
            hub.ready().await.unwrap();
            Self {
                directory,
                hub,
                world: World::default(),
            }
        }
        fn open(&self) -> (Arc<Service>, mpsc::UnboundedReceiver<Job>) {
            Service::open(self.directory.path().join("jobs.json"), self.hub.handle())
        }
        /// Start a run as the scheduler does. Returns when it began.
        async fn start(&self, service: &Arc<Service>) -> i64 {
            let (now, job) = {
                let mut state = service.state.lock().unwrap();
                let now = Utc::now();
                state.next.insert("tidy".into(), now);
                (now, state.jobs[0].clone())
            };
            assert_eq!(service.due(now).len(), 1, "the job starts");
            service.clone().execute_with_runner(job, &self.world).await;
            service.state.lock().unwrap().following["tidy"].started_at
        }
    }
    fn listed(service: &Service) -> Value {
        service.list(&hub_owner()).unwrap()["jobs"][0].clone()
    }
    fn runs(service: &Service) -> Vec<Run> {
        let state = service.state.lock().unwrap();
        state.history.get("tidy").cloned().unwrap_or_default()
    }
    fn at(mode: &str, turn: Option<(&str, i64)>) -> Value {
        let mut row = json!({"sessionId":"s1","mode":mode});
        if let Some((outcome, at)) = turn {
            row["lastTurn"] = json!({"outcome":outcome,"at":at,"reason":null});
        }
        row
    }

    #[tokio::test]
    async fn a_run_is_what_its_agent_did() {
        let fixture = Fixture::new("").await;
        let (service, _inbox) = fixture.open();
        let started = fixture.start(&service).await;
        // Started is not done.
        assert!(runs(&service).is_empty());
        assert_eq!(listed(&service)["running"], true);
        assert_eq!(listed(&service)["run"]["status"], "running");

        let now = started + 60_000;
        fixture.world.set(at("approval", None));
        service.follow(&fixture.world, now).await;
        let row = listed(&service);
        assert_eq!(row["run"]["status"], "waiting");
        assert_eq!(row["run"]["sessionId"], "s1");
        assert!(runs(&service).is_empty());

        // The next one is skipped meanwhile, and says why.
        service
            .state
            .lock()
            .unwrap()
            .next
            .insert("tidy".into(), Utc::now());
        assert!(service.due(Utc::now()).is_empty());
        let skipped = &runs(&service)[0];
        assert_eq!(skipped.status, "skipped");
        assert!(skipped.detail.contains("waiting for you"));

        // Its turn is over, but only just: the next message may follow.
        fixture.world.set(at("input", Some(("finished", now))));
        service.follow(&fixture.world, now + 1_000).await;
        assert_eq!(listed(&service)["run"]["status"], "running");
        service.follow(&fixture.world, now + 10_000).await;
        let run = &runs(&service)[0];
        assert_eq!(
            (run.status.as_str(), run.detail.as_str()),
            ("ok", "All tidy.")
        );
        assert_eq!((run.started_at, run.finished_at), (started, now + 10_000));
        assert_eq!(run.session_id, "s1");
        assert!(listed(&service).get("running").is_none());
        assert!(listed(&service).get("run").is_none());
    }

    #[tokio::test]
    async fn a_failed_agent_fails_the_run_and_notifies() {
        use crate::protocol::Frame;
        let fixture = Fixture::new("").await;
        let mut heard = fixture.hub.handle().connect().await.unwrap();
        heard.recv().await.unwrap();
        heard
            .send(Frame {
                topics: vec!["notifications.posted".into()],
                ..Frame::op("subscribe")
            })
            .unwrap();
        heard.recv().await.unwrap();
        let (service, _inbox) = fixture.open();
        for (row, why, tells) in [
            (json!({"mode":"input"}), "Overloaded", true),
            (json!({"mode":"stopped"}), "cut off", true),
            (json!({"mode":"input"}), "stopped", false),
        ] {
            let started = fixture.start(&service).await;
            let outcome = match why {
                "Overloaded" => "failed",
                "cut off" => "interrupted",
                _ => "stopped",
            };
            let mut row = row;
            row["sessionId"] = json!("s1");
            row["lastTurn"] = json!({"outcome":outcome,"at":started,
                "reason":(why == "Overloaded").then_some("API Error: Overloaded")});
            fixture.world.set(row);
            service.follow(&fixture.world, started + 60_000).await;
            if why == "cut off" {
                assert!(listed(&service)["run"].is_object(), "a switch may follow");
                service.follow(&fixture.world, started + 100_000).await;
            }
            let run = &runs(&service)[0];
            assert_eq!(run.status, "error");
            assert!(run.detail.contains(why), "{}", run.detail);
            let notice = tokio::time::timeout(Duration::from_millis(300), heard.recv()).await;
            assert_eq!(notice.is_ok(), tells, "{why}");
        }
    }

    #[tokio::test]
    async fn an_ended_or_deleted_session_does_not_leave_the_run_open() {
        let fixture = Fixture::new("").await;
        let (service, _inbox) = fixture.open();
        let started = fixture.start(&service).await;
        fixture.world.set(at("stopped", None));
        service.follow(&fixture.world, started + 60_000).await;
        assert!(runs(&service).is_empty(), "a provider switch may follow");
        service.follow(&fixture.world, started + 100_000).await;
        assert!(runs(&service)[0].detail.contains("ended before"));

        let started = fixture.start(&service).await;
        fixture.world.rows.lock().unwrap().clear();
        service.follow(&fixture.world, started + 60_000).await;
        assert_eq!(runs(&service).len(), 1, "a hub still reading its sessions");
        service.follow(&fixture.world, started + 300_000).await;
        assert!(runs(&service)[0].detail.contains("deleted"));
    }

    #[tokio::test]
    async fn a_run_is_followed_on_after_a_restart() {
        let fixture = Fixture::new("").await;
        let (service, _inbox) = fixture.open();
        let started = fixture.start(&service).await;
        drop(service);
        let (service, _inbox) = fixture.open();
        assert!(runs(&service).is_empty(), "not cut short");
        assert_eq!(listed(&service)["run"]["sessionId"], "s1");
        fixture.world.set(at("input", Some(("finished", started))));
        service.follow(&fixture.world, started + 60_000).await;
        assert_eq!(runs(&service)[0].status, "ok");

        // Stopped between the launch and its answer: found by its job.
        let began = Utc::now().timestamp_millis();
        std::fs::write(
            fixture.directory.path().join("jobs-state.json"),
            json!({"running":{"tidy":began}}).to_string(),
        )
        .unwrap();
        let (service, _inbox) = fixture.open();
        let mut row = at("responding", None);
        row["jobId"] = json!("tidy");
        row["startedAt"] = json!(began - 60_000);
        fixture.world.set(row.clone());
        service.follow(&fixture.world, began + 1_000).await;
        assert!(
            listed(&service)["run"].get("sessionId").is_none(),
            "an earlier run's"
        );
        row["startedAt"] = json!(began + 500);
        fixture.world.set(row);
        service.follow(&fixture.world, began + 2_000).await;
        assert_eq!(listed(&service)["run"]["sessionId"], "s1");
    }

    #[tokio::test]
    async fn a_run_goes_on_with_its_agents_and_its_next_provider() {
        let fixture = Fixture::new("").await;
        let (service, _inbox) = fixture.open();
        let started = fixture.start(&service).await;
        fixture.world.set(at("input", Some(("finished", started))));
        fixture
            .world
            .set(json!({"sessionId":"worker","parentSessionId":"s1","mode":"responding"}));
        service.follow(&fixture.world, started + 60_000).await;
        assert!(runs(&service).is_empty(), "its worker reports to it");

        fixture.world.set(at("stopped", Some(("limit", started))));
        fixture
            .world
            .set(json!({"sessionId":"worker","mode":"stopped"}));
        fixture
            .world
            .set(json!({"sessionId":"s2","continuesFrom":"s1","mode":"responding"}));
        service.follow(&fixture.world, started + 60_000).await;
        assert_eq!(listed(&service)["run"]["sessionId"], "s2");
        assert!(runs(&service).is_empty());
    }

    #[tokio::test]
    async fn a_queued_run_is_followed_from_its_queue_item() {
        let fixture = Fixture::new("local").await;
        let (service, _inbox) = fixture.open();
        let started = fixture.start(&service).await;
        *fixture.world.queue.lock().unwrap() = vec![json!({"id":"q1","state":"queued"})];
        service.follow(&fixture.world, started + 60_000).await;
        assert_eq!(listed(&service)["run"]["status"], "running");
        *fixture.world.queue.lock().unwrap() =
            vec![json!({"id":"q1","state":"running","sessionId":"s1"})];
        fixture.world.set(at("approval", None));
        service.follow(&fixture.world, started + 63_000).await;
        assert_eq!(listed(&service)["run"]["status"], "waiting");
        // The queue lets go of an agent that waits for the user; the run
        // does not.
        *fixture.world.queue.lock().unwrap() = vec![];
        service.follow(&fixture.world, started + 600_000).await;
        assert!(runs(&service).is_empty());
    }

    #[tokio::test]
    async fn nothing_answering_for_a_moment_ends_nothing() {
        let fixture = Fixture::new("").await;
        let (service, _inbox) = fixture.open();
        let started = fixture.start(&service).await;
        fixture.world.set(at("responding", None));
        let away = |yes| {
            fixture
                .world
                .away
                .store(yes, std::sync::atomic::Ordering::Relaxed)
        };
        away(true);
        service.follow(&fixture.world, started + 10_000).await;
        away(false);
        service.follow(&fixture.world, started + 20_000).await;
        away(true);
        service.follow(&fixture.world, started + 200_000).await;
        assert!(runs(&service).is_empty(), "the wait starts over");
    }
}
