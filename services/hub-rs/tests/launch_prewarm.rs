//! Resume pre-warm in the launch lifecycle: what is prepared, what is
//! recorded (nothing), when a launch adopts it, and that every way it ends
//! stops the engine's CLI and revokes its credential.
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use workspacer_hub::services::launch::agent_lifecycle::{
    LaunchEngine, LaunchPreparation, Lifecycle, Operation, Phase,
};
use workspacer_hub::services::launch::spawn_plan;

#[derive(Default)]
struct Fake {
    events: Mutex<Vec<String>>,
    /// The request of every spawn and pre-warm, in order.
    requests: Mutex<Vec<Value>>,
    live_rows: Mutex<Vec<Value>>,
    refuse_prewarm: AtomicBool,
    hold_prewarm: AtomicBool,
    release: tokio::sync::Notify,
    /// The engine's inventory read waits for `release_inventory`.
    hold_inventory: AtomicBool,
    release_inventory: tokio::sync::Notify,
    inventory_reads: std::sync::atomic::AtomicUsize,
    /// The engine refuses spawns, before it would claim a pre-warm (a 4xx).
    reject_spawn: AtomicBool,
    /// The token of every discard, in order.
    discarded_tokens: Mutex<Vec<String>>,
}
impl Fake {
    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
    fn count(&self, event: &str) -> usize {
        self.events().iter().filter(|e| e.as_str() == event).count()
    }
    fn push(&self, event: String) {
        self.events.lock().unwrap().push(event);
    }
}
impl LaunchPreparation for Fake {
    fn sweep<'a>(&'a self, live: &'a std::collections::BTreeSet<String>) -> Operation<'a, ()> {
        Box::pin(async move {
            self.push(format!(
                "sweep {}",
                live.iter().cloned().collect::<Vec<_>>().join(",")
            ));
            Ok(())
        })
    }
    fn prepare<'a>(
        &'a self,
        plan: &'a mut spawn_plan::Plan,
        generation: &'a str,
    ) -> Operation<'a, ()> {
        Box::pin(async move {
            self.push(format!("prepare {generation}"));
            plan.request["extra_args"] =
                json!(["--mcp-config", format!("/tmp/{}.json", plan.session_id)]);
            Ok(())
        })
    }
    fn revoke<'a>(&'a self, _: &'a str, generation: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            self.push(format!("revoke {generation}"));
            Ok(())
        })
    }
}
impl LaunchEngine for Fake {
    fn sessions(&self) -> Operation<'_, Value> {
        Box::pin(async {
            self.inventory_reads.fetch_add(1, Ordering::SeqCst);
            if self.hold_inventory.load(Ordering::SeqCst) {
                self.release_inventory.notified().await;
            }
            Ok(Value::Array(self.live_rows.lock().unwrap().clone()))
        })
    }
    fn spawn<'a>(&'a self, plan: &'a spawn_plan::Plan) -> Operation<'a, Value> {
        Box::pin(async move {
            self.push("spawn".into());
            self.requests.lock().unwrap().push(plan.request.clone());
            if self.reject_spawn.load(Ordering::SeqCst) {
                return Err(claudemon::daemon::embedded::CommandRejected {
                    status: 400,
                    message: "unusable cwd".into(),
                }
                .into());
            }
            Ok(json!({"session_id":plan.session_id,"first_message_queued":true}))
        })
    }
    fn stop<'a>(&'a self, _: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            self.push("stop".into());
            Ok(())
        })
    }
    fn prewarm<'a>(&'a self, plan: &'a spawn_plan::Plan) -> Operation<'a, Value> {
        Box::pin(async move {
            self.push("prewarm".into());
            self.requests.lock().unwrap().push(plan.request.clone());
            if self.hold_prewarm.load(Ordering::SeqCst) {
                self.release.notified().await;
            }
            if self.refuse_prewarm.load(Ordering::SeqCst) {
                return Ok(json!({"prewarmed": false, "reason": "session-start-hook"}));
            }
            Ok(json!({"prewarmed": true}))
        })
    }
    fn discard_prewarm<'a>(&'a self, session: &'a str, token: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            self.push(format!("discard {session}"));
            self.discarded_tokens.lock().unwrap().push(token.to_owned());
            Ok(())
        })
    }
}

/// A paused Claude stream session's resume, as launch.spawn resolves it.
fn resume(home: &std::path::Path, extra: Value) -> spawn_plan::Plan {
    resume_of("paused", home, extra)
}

/// [`resume`] of session `id`.
fn resume_of(id: &str, home: &std::path::Path, extra: Value) -> spawn_plan::Plan {
    let mut params = json!({"cwd":home,"provider":"claude","transport":"stream","resumeSessionId":id,"label":"kept"});
    for (key, value) in extra.as_object().unwrap() {
        params[key] = value.clone();
    }
    spawn_plan::resolve(&params, &json!({}), None, home, id, false).unwrap()
}

/// The claim token the engine was given for the `n`th request (from 0).
fn token_of(fake: &Fake, n: usize) -> String {
    fake.requests.lock().unwrap()[n]["warm"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn generation_of(event: &str) -> String {
    event.split_once(' ').unwrap().1.to_owned()
}

async fn until(mut cond: impl FnMut() -> bool) {
    for _ in 0..2000 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("condition never held");
}

fn open(dir: &std::path::Path, fake: &Arc<Fake>) -> Arc<Lifecycle> {
    Lifecycle::open(dir.join("launch.json"), fake.clone(), fake.clone()).unwrap()
}

#[tokio::test]
async fn a_prewarm_is_prepared_but_recorded_nowhere_and_its_launch_adopts_it() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    let answer = service
        .prewarm(resume(dir.path(), json!({})))
        .await
        .unwrap();
    assert_eq!(answer, json!({"prewarmed": true}));
    assert!(service.records().is_empty(), "no journal record");
    assert!(!dir.path().join("launch.json").exists(), "nothing written");
    assert_eq!(service.prewarmed().as_deref(), Some("paused"));
    let prepared = fake.events()[0].clone();
    let generation = generation_of(&prepared);
    let warm = fake.requests.lock().unwrap()[0].clone();
    let token = warm["warm"].as_str().unwrap().to_owned();
    assert!(warm.get("first_message").is_none());

    let receipt = service
        .launch(resume(dir.path(), json!({"message":"carry on"})))
        .await
        .unwrap();
    assert_eq!(receipt["messageQueued"], true);
    assert_eq!(
        fake.count(&prepared),
        1,
        "prepared once: {:?}",
        fake.events()
    );
    assert!(
        !fake
            .events()
            .iter()
            .any(|e| e.starts_with("revoke") || e.starts_with("discard"))
    );
    let sent = fake.requests.lock().unwrap()[1].clone();
    assert_eq!(sent["warm"], token.as_str(), "presents the claim token");
    assert_eq!(sent["first_message"], "carry on");
    assert_eq!(
        sent["extra_args"], warm["extra_args"],
        "the prepared launch"
    );
    let record = service.record("paused").unwrap();
    assert_eq!(record.generation, generation, "the pre-warm's credential");
    assert_eq!(record.phase, Phase::Running);
    assert_eq!(service.prewarmed(), None);
}

#[tokio::test]
async fn a_launch_asking_for_another_launch_discards_the_prewarm_and_prepares_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    service
        .prewarm(resume(dir.path(), json!({})))
        .await
        .unwrap();
    let warm = generation_of(&fake.events()[0]);
    service
        .launch(resume(dir.path(), json!({"message":"go","model":"opus"})))
        .await
        .unwrap();
    let events = fake.events();
    let discard = events.iter().position(|e| e == "discard paused").unwrap();
    let revoke = events
        .iter()
        .position(|e| *e == format!("revoke {warm}"))
        .unwrap();
    let spawn = events.iter().position(|e| e == "spawn").unwrap();
    assert!(discard < revoke && revoke < spawn, "{events:?}");
    assert_eq!(
        events.iter().filter(|e| e.starts_with("prepare")).count(),
        2
    );
    let sent = fake.requests.lock().unwrap()[1].clone();
    assert!(sent.get("warm").is_none());
    assert_ne!(service.record("paused").unwrap().generation, warm);
}

#[tokio::test]
async fn a_launch_of_another_session_leaves_the_prewarm_alone() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    service
        .prewarm(resume(dir.path(), json!({})))
        .await
        .unwrap();
    let other = spawn_plan::resolve(
        &json!({"cwd":dir.path(),"provider":"claude","transport":"stream","message":"hi"}),
        &json!({}),
        None,
        dir.path(),
        "fresh",
        false,
    )
    .unwrap();
    service.launch(other).await.unwrap();
    assert_eq!(service.prewarmed().as_deref(), Some("paused"));
    assert!(!fake.events().iter().any(|e| e.starts_with("discard")));
}

#[tokio::test]
async fn discarding_stops_the_cli_then_revokes_and_leaves_no_record() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    service
        .prewarm(resume(dir.path(), json!({})))
        .await
        .unwrap();
    let warm = generation_of(&fake.events()[0]);
    assert!(!service.discard_prewarm(Some("other")).await);
    assert!(service.discard_prewarm(Some("paused")).await);
    assert_eq!(
        fake.events()[2..],
        ["discard paused".to_owned(), format!("revoke {warm}")]
    );
    assert!(!service.discard_prewarm(None).await, "nothing left");
    assert!(service.records().is_empty());
    // Switching back pre-warms afresh, with a new credential.
    service
        .prewarm(resume(dir.path(), json!({})))
        .await
        .unwrap();
    assert_ne!(generation_of(&fake.events()[4]), warm);
}

#[tokio::test]
async fn a_new_prewarm_replaces_the_old_and_an_unadopted_one_expires() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    service
        .prewarm(resume(dir.path(), json!({})))
        .await
        .unwrap();
    let first = generation_of(&fake.events()[0]);
    service
        .prewarm_for(resume(dir.path(), json!({})), Duration::from_millis(50))
        .await
        .unwrap();
    let events = fake.events();
    assert_eq!(
        events[2..4],
        ["discard paused".to_owned(), format!("revoke {first}")]
    );
    let second = generation_of(&events[4]);
    until(|| fake.events().contains(&format!("revoke {second}"))).await;
    assert_eq!(service.prewarmed(), None);
    // The first one's TTL found nothing of its own to expire.
    assert_eq!(fake.count(&format!("revoke {first}")), 1);
}

#[tokio::test]
async fn a_message_while_the_prewarm_starts_waits_for_it_and_adopts_it() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    fake.hold_prewarm.store(true, Ordering::SeqCst);
    let service = open(dir.path(), &fake);
    let prewarm = {
        let (service, plan) = (service.clone(), resume(dir.path(), json!({})));
        tokio::spawn(async move { service.prewarm(plan).await })
    };
    until(|| fake.events().contains(&"prewarm".to_owned())).await;
    let launch = {
        let (service, plan) = (
            service.clone(),
            resume(dir.path(), json!({"message":"now"})),
        );
        tokio::spawn(async move { service.launch(plan).await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!launch.is_finished(), "the launch waits for the pre-warm");
    // Another pre-warm meanwhile is refused, not queued.
    assert_eq!(
        service
            .prewarm(resume(dir.path(), json!({})))
            .await
            .unwrap(),
        json!({"prewarmed": false, "reason": "launch-in-flight"})
    );
    fake.release.notify_one();
    assert_eq!(prewarm.await.unwrap().unwrap()["prewarmed"], true);
    launch.await.unwrap().unwrap();
    assert_eq!(
        fake.events()
            .iter()
            .filter(|e| e.starts_with("prepare"))
            .count(),
        1
    );
    let sent = fake.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(sent["first_message"], "now");
    assert!(sent["warm"].is_string());
}

#[tokio::test]
async fn a_live_session_an_engine_refusal_or_a_message_is_not_prewarmed() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    // Never with a message: that is a launch.
    assert_eq!(
        service
            .prewarm(resume(dir.path(), json!({"message":"hi"})))
            .await
            .unwrap()["reason"],
        "unsupported"
    );
    fake.live_rows
        .lock()
        .unwrap()
        .push(json!({"session_id":"paused","mode":"input"}));
    assert_eq!(
        service
            .prewarm(resume(dir.path(), json!({})))
            .await
            .unwrap()["reason"],
        "live"
    );
    fake.live_rows.lock().unwrap().clear();
    fake.refuse_prewarm.store(true, Ordering::SeqCst);
    assert_eq!(
        service
            .prewarm(resume(dir.path(), json!({})))
            .await
            .unwrap(),
        json!({"prewarmed": false, "reason": "session-start-hook"})
    );
    let events = fake.events();
    let generation = generation_of(&events[0]);
    assert_eq!(
        events,
        [
            format!("prepare {generation}"),
            "prewarm".into(),
            format!("revoke {generation}")
        ]
    );
    assert_eq!(service.prewarmed(), None);
    assert!(service.records().is_empty());
}

#[tokio::test]
async fn closing_discards_the_prewarm() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    service
        .prewarm(resume(dir.path(), json!({})))
        .await
        .unwrap();
    service.close().await;
    assert!(fake.events().contains(&"discard paused".to_owned()));
    assert_eq!(service.prewarmed(), None);
}

/// The credential sweep keeps the pre-warm's: its CLI is using it.
#[tokio::test]
async fn reconciliation_does_not_sweep_the_prewarms_credential() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    service
        .prewarm(resume(dir.path(), json!({})))
        .await
        .unwrap();
    service.reconcile().await.unwrap();
    assert!(
        fake.events().contains(&"sweep paused".to_owned()),
        "{:?}",
        fake.events()
    );
    service.discard_prewarm(None).await;
    service.reconcile().await.unwrap();
    assert_eq!(fake.events().last().unwrap(), "sweep ");
}

/// An engine refusal that comes before the engine would claim the pre-warm
/// (a 4xx) leaves the CLI held there: the launch discards it by its token
/// and revokes its credential.
#[tokio::test]
async fn an_engine_refusal_before_the_claim_discards_the_adopted_prewarm() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    service
        .prewarm(resume(dir.path(), json!({})))
        .await
        .unwrap();
    let warm = generation_of(&fake.events()[0]);
    let token = token_of(&fake, 0);
    fake.reject_spawn.store(true, Ordering::SeqCst);
    assert!(
        service
            .launch(resume(dir.path(), json!({"message":"go"})))
            .await
            .is_err()
    );
    let events = fake.events();
    let spawn = events.iter().position(|e| e == "spawn").unwrap();
    let discard = events.iter().position(|e| e == "discard paused").unwrap();
    assert!(spawn < discard, "{events:?}");
    assert_eq!(*fake.discarded_tokens.lock().unwrap(), [token]);
    assert_eq!(fake.count(&format!("revoke {warm}")), 1, "{events:?}");
    assert_eq!(service.prewarmed(), None);
    assert_eq!(service.record("paused").unwrap().phase, Phase::Failed);
}

/// A launch whose journal write fails after it took the pre-warm still
/// retires it: the CLI is discarded and its credential revoked.
#[tokio::test]
async fn a_journal_failure_after_adoption_retires_the_prewarm() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    service
        .prewarm(resume(dir.path(), json!({})))
        .await
        .unwrap();
    let warm = generation_of(&fake.events()[0]);
    // The journal cannot be written: a directory where its file goes.
    std::fs::create_dir(dir.path().join("launch.json")).unwrap();
    let mut plan = resume(dir.path(), json!({"message":"go"}));
    // Evidence makes the launch pay a journal write before the engine.
    plan.metadata["dispatchAdmission"] = json!({"admitted": true});
    assert!(service.launch(plan).await.is_err());
    let events = fake.events();
    assert!(!events.contains(&"spawn".to_owned()), "{events:?}");
    assert!(events.contains(&"discard paused".to_owned()), "{events:?}");
    assert_eq!(fake.count(&format!("revoke {warm}")), 1, "{events:?}");
    assert_eq!(service.prewarmed(), None);
}

/// A cancel that arrives while the pre-warm is still starting is not lost:
/// the pre-warm is discarded as it lands.
#[tokio::test]
async fn a_cancel_before_the_prewarm_is_held_discards_it_when_it_lands() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    fake.hold_prewarm.store(true, Ordering::SeqCst);
    let service = open(dir.path(), &fake);
    let prewarm = {
        let (service, plan) = (service.clone(), resume(dir.path(), json!({})));
        tokio::spawn(async move { service.prewarm(plan).await })
    };
    until(|| fake.events().contains(&"prewarm".to_owned())).await;
    assert!(
        service.discard_prewarm(Some("paused")).await,
        "the starting pre-warm is found"
    );
    fake.release.notify_one();
    assert_eq!(
        prewarm.await.unwrap().unwrap(),
        json!({"prewarmed": false, "reason": "cancelled"})
    );
    let generation = generation_of(&fake.events()[0]);
    let events = fake.events();
    assert!(events.contains(&"discard paused".to_owned()), "{events:?}");
    assert_eq!(fake.count(&format!("revoke {generation}")), 1);
    assert_eq!(service.prewarmed(), None);
}

/// The engine is told which pre-warm to discard by its token, so a newer
/// pre-warm of the same session is never taken by the old one's discard.
#[tokio::test]
async fn retiring_a_prewarm_names_its_own_token_not_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    service
        .prewarm(resume(dir.path(), json!({})))
        .await
        .unwrap();
    service
        .prewarm(resume(dir.path(), json!({})))
        .await
        .unwrap();
    let (first, second) = (token_of(&fake, 0), token_of(&fake, 1));
    assert_ne!(first, second);
    assert_eq!(
        *fake.discarded_tokens.lock().unwrap(),
        [first],
        "only the replaced one"
    );
    assert!(service.discard_prewarm(Some("paused")).await);
    assert_eq!(fake.discarded_tokens.lock().unwrap().last(), Some(&second));
}

/// Each client (bus connection) holds its own: one client's cancel or next
/// pre-warm never takes another client's. Any client's launch adopts it, and the hub holds
/// at most `MAX_PREWARMS`, the oldest going first.
#[tokio::test]
async fn clients_hold_their_own_prewarms_up_to_the_cap() {
    use workspacer_hub::services::launch::agent_lifecycle::{MAX_PREWARMS, PREWARM_TTL};
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    service
        .prewarm_by(1, resume_of("a", dir.path(), json!({})), PREWARM_TTL)
        .await
        .unwrap();
    service
        .prewarm_by(2, resume_of("b", dir.path(), json!({})), PREWARM_TTL)
        .await
        .unwrap();
    assert_eq!(service.prewarmed_sessions(), ["a", "b"]);
    // Client 2 looks elsewhere: only its own goes.
    assert!(!service.discard_prewarm_by(2, Some("a")).await);
    assert!(service.discard_prewarm_by(2, None).await);
    assert_eq!(service.prewarmed_sessions(), ["a"]);
    // Client 1's next pre-warm replaces its own only.
    service
        .prewarm_by(2, resume_of("b", dir.path(), json!({})), PREWARM_TTL)
        .await
        .unwrap();
    service
        .prewarm_by(1, resume_of("c", dir.path(), json!({})), PREWARM_TTL)
        .await
        .unwrap();
    assert_eq!(service.prewarmed_sessions(), ["b", "c"]);
    // A pre-warm of a session another client holds takes it over: one CLI
    // per session.
    service
        .prewarm_by(3, resume_of("b", dir.path(), json!({})), PREWARM_TTL)
        .await
        .unwrap();
    assert_eq!(service.prewarmed_sessions(), ["c", "b"]);
    // Past the cap the oldest goes.
    for owner in 4..(4 + MAX_PREWARMS as u64) {
        service
            .prewarm_by(
                owner,
                resume_of(&format!("s{owner}"), dir.path(), json!({})),
                PREWARM_TTL,
            )
            .await
            .unwrap();
    }
    assert_eq!(service.prewarmed_sessions().len(), MAX_PREWARMS);
    assert!(!service.prewarmed_sessions().contains(&"c".to_owned()));
    // Another client's launch adopts it.
    let last = format!("s{}", 3 + MAX_PREWARMS as u64);
    let receipt = service
        .launch(resume_of(&last, dir.path(), json!({"message":"go"})))
        .await
        .unwrap();
    assert_eq!(receipt["messageQueued"], true);
    let sent = fake.requests.lock().unwrap().last().cloned().unwrap();
    assert!(sent["warm"].is_string(), "adopted");
    assert!(!service.prewarmed_sessions().contains(&last));
}

/// A cancel never takes a live client's pre-warm: client 1 pre-warmed a
/// session, client 2's pre-warm of it replaced 1's, and 1 (still thinking it
/// holds one) cancels it while 2 is looking at it.
#[tokio::test]
async fn a_cancel_never_takes_a_live_clients_prewarm() {
    use workspacer_hub::services::launch::agent_lifecycle::PREWARM_TTL;
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    service
        .prewarm_by(1, resume_of("s", dir.path(), json!({})), PREWARM_TTL)
        .await
        .unwrap();
    service
        .prewarm_by(2, resume_of("s", dir.path(), json!({})), PREWARM_TTL)
        .await
        .unwrap();
    assert!(!service.holds_prewarm(1) && service.holds_prewarm(2));
    assert!(!service.discard_prewarm_by(1, Some("s")).await);
    assert!(!service.discard_prewarm_by(1, None).await);
    assert!(
        !service.discard_prewarm_by(7, Some("s")).await,
        "nor anyone's"
    );
    assert_eq!(service.prewarmed_sessions(), ["s"]);
    assert!(service.holds_prewarm(2), "2 keeps it");
}

/// A client that reconnected has a new connection, so its cancel names a
/// pre-warm held under its old one: a cancel of a session takes another
/// client's pre-warm of it once that client's connection has closed (before
/// the close's own discard lands), and never one of a live client.
#[tokio::test]
async fn a_reconnected_clients_cancel_takes_the_prewarm_its_old_connection_held() {
    use workspacer_hub::services::launch::agent_lifecycle::PREWARM_TTL;
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    service
        .prewarm_by(1, resume_of("a", dir.path(), json!({})), PREWARM_TTL)
        .await
        .unwrap();
    service
        .prewarm_by(2, resume_of("b", dir.path(), json!({})), PREWARM_TTL)
        .await
        .unwrap();
    assert!(!service.discard_prewarm_by(7, Some("a")).await, "1 is live");
    // Client 1's connection closed; the discard that follows has not landed.
    assert!(service.connection_closed(1), "it holds one");
    assert!(
        !service.discard_prewarm_by(7, None).await,
        "names no session"
    );
    assert!(!service.discard_prewarm_by(7, Some("b")).await, "2 is live");
    assert_eq!(service.prewarmed_sessions(), ["a", "b"]);
    let token = token_of(&fake, 0);
    // Client 1 came back as connection 7.
    assert!(service.discard_prewarm_by(7, Some("a")).await);
    assert_eq!(service.prewarmed_sessions(), ["b"]);
    assert_eq!(fake.discarded_tokens.lock().unwrap().last(), Some(&token));
    assert!(!service.discard_prewarm_by(7, Some("a")).await, "gone");
    assert!(
        !service.discard_prewarms_of(1).await,
        "the close finds none"
    );
}

/// A pre-warm whose client's connection closed while it was on its way is
/// never held for nobody: closed while it waited on the engine's inventory
/// (before it was pending), it is skipped; closed while it started, with the
/// close's discard never sent, it is discarded as it lands.
#[tokio::test]
async fn a_prewarm_whose_connection_closed_on_its_way_is_not_held() {
    use workspacer_hub::services::launch::agent_lifecycle::PREWARM_TTL;
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    fake.hold_inventory.store(true, Ordering::SeqCst);
    let waiting = {
        let (service, plan) = (service.clone(), resume_of("a", dir.path(), json!({})));
        tokio::spawn(async move { service.prewarm_by(1, plan, PREWARM_TTL).await })
    };
    until(|| fake.inventory_reads.load(Ordering::SeqCst) == 1).await;
    assert!(!service.connection_closed(1), "nothing pending yet");
    fake.hold_inventory.store(false, Ordering::SeqCst);
    fake.release_inventory.notify_one();
    assert_eq!(
        waiting.await.unwrap().unwrap(),
        json!({"prewarmed": false, "reason": "closed"})
    );
    assert_eq!(fake.count("prewarm"), 0, "never started");
    assert!(service.prewarmed_sessions().is_empty());

    fake.hold_prewarm.store(true, Ordering::SeqCst);
    let starting = {
        let (service, plan) = (service.clone(), resume_of("b", dir.path(), json!({})));
        tokio::spawn(async move { service.prewarm_by(2, plan, PREWARM_TTL).await })
    };
    until(|| fake.count("prewarm") == 1).await;
    // Recorded, but its discard never ran (no runtime at the close, say).
    assert!(service.connection_closed(2), "one starting counts");
    fake.release.notify_one();
    assert_eq!(
        starting.await.unwrap().unwrap(),
        json!({"prewarmed": false, "reason": "cancelled"})
    );
    assert!(service.prewarmed_sessions().is_empty());
    assert_eq!(
        fake.discarded_tokens.lock().unwrap().len(),
        1,
        "its CLI stopped"
    );
    let generation = generation_of(&fake.events()[0]);
    assert_eq!(fake.count(&format!("revoke {generation}")), 1);
}

/// A client's pre-warms go when its connection closes, including one still
/// starting (discarded as it lands); other clients' stay.
#[tokio::test]
async fn a_closed_connection_discards_its_prewarms() {
    use workspacer_hub::services::launch::agent_lifecycle::PREWARM_TTL;
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = open(dir.path(), &fake);
    service
        .prewarm_by(1, resume_of("a", dir.path(), json!({})), PREWARM_TTL)
        .await
        .unwrap();
    service
        .prewarm_by(2, resume_of("b", dir.path(), json!({})), PREWARM_TTL)
        .await
        .unwrap();
    assert!(service.holds_prewarm(1) && service.holds_prewarm(2));
    assert!(!service.holds_prewarm(3));
    assert!(service.discard_prewarms_of(1).await);
    assert_eq!(service.prewarmed_sessions(), ["b"]);
    assert!(!service.holds_prewarm(1));
    assert!(!service.discard_prewarms_of(1).await);

    fake.hold_prewarm.store(true, Ordering::SeqCst);
    let starting = {
        let (service, plan) = (service.clone(), resume_of("c", dir.path(), json!({})));
        tokio::spawn(async move { service.prewarm_by(3, plan, PREWARM_TTL).await })
    };
    until(|| fake.count("prewarm") == 3).await;
    assert!(service.holds_prewarm(3), "one starting counts");
    assert!(service.discard_prewarms_of(3).await);
    fake.release.notify_one();
    assert_eq!(
        starting.await.unwrap().unwrap(),
        json!({"prewarmed": false, "reason": "cancelled"})
    );
    assert_eq!(service.prewarmed_sessions(), ["b"]);
}
