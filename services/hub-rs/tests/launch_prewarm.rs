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
        Box::pin(async { Ok(Value::Array(self.live_rows.lock().unwrap().clone())) })
    }
    fn spawn<'a>(&'a self, plan: &'a spawn_plan::Plan) -> Operation<'a, Value> {
        Box::pin(async move {
            self.push("spawn".into());
            self.requests.lock().unwrap().push(plan.request.clone());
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
    fn discard_prewarm<'a>(&'a self, session: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            self.push(format!("discard {session}"));
            Ok(())
        })
    }
}

/// A paused Claude stream session's resume, as launch.spawn resolves it.
fn resume(home: &std::path::Path, extra: Value) -> spawn_plan::Plan {
    let mut params = json!({"cwd":home,"provider":"claude","transport":"stream","resumeSessionId":"paused","label":"kept"});
    for (key, value) in extra.as_object().unwrap() {
        params[key] = value.clone();
    }
    spawn_plan::resolve(&params, &json!({}), None, home, "paused", false).unwrap()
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
