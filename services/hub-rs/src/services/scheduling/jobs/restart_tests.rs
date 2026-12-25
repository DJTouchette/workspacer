//! What the scheduler still knows after the hub stopped.
use super::*;
use crate::Options;

struct Fixture {
    directory: tempfile::TempDir,
    hub: crate::Hub,
}
impl Fixture {
    async fn new(jobs: Value) -> Self {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("jobs.json"),
            json!({"jobs":jobs}).to_string(),
        )
        .unwrap();
        let hub = crate::Hub::start(Options::default()).unwrap();
        hub.ready().await.unwrap();
        Self { directory, hub }
    }
    /// A hub starting on this directory.
    fn open(&self) -> (Arc<Service>, mpsc::UnboundedReceiver<Job>) {
        Service::open(self.directory.path().join("jobs.json"), self.hub.handle())
    }
    fn state(&self) -> Value {
        let raw = std::fs::read(self.directory.path().join("jobs-state.json")).unwrap();
        serde_json::from_slice(&raw).unwrap()
    }
    /// Move a job's saved due time by `minutes`, as time passing would.
    fn shift(&self, id: &str, minutes: i64) {
        let mut state = self.state();
        let at = state["due"][id]["at"].as_i64().unwrap() + minutes * 60_000;
        state["due"][id]["at"] = json!(at);
        std::fs::write(
            self.directory.path().join("jobs-state.json"),
            state.to_string(),
        )
        .unwrap();
    }
}
fn job(id: &str, trigger: Value) -> Value {
    json!({"id":id,"name":id,"enabled":true,"createdAt":1,"updatedAt":1,"trigger":trigger,
        "action":{"kind":"call","call":{"method":"fixture"}}})
}
fn ids(jobs: Vec<Job>) -> Vec<String> {
    jobs.into_iter().map(|job| job.id).collect()
}

#[tokio::test]
async fn a_fire_missed_while_the_hub_was_off_runs_once_on_the_next_start() {
    let fixture = Fixture::new(json!([
        job("daily", json!({"kind":"daily","at":"03:00"})),
        job("hourly", json!({"kind":"interval","everyMinutes":60})),
        job("later", json!({"kind":"interval","everyMinutes":60})),
    ]))
    .await;
    drop(fixture.open());
    // Several days off: one fire each, not one for every day.
    fixture.shift("daily", -4 * 24 * 60);
    fixture.shift("hourly", -4 * 24 * 60);
    fixture.shift("later", -45);
    let (service, _inbox) = fixture.open();
    let now = Utc::now();
    assert_eq!(ids(service.due(now)), ["daily", "hourly"]);
    assert_eq!(ids(service.due(now)), Vec::<String>::new());
    // An interval keeps its remaining wait instead of starting over.
    let state = service.state.lock().unwrap();
    let wait = state.next["later"] - now;
    assert!(
        (13..=15).contains(&wait.num_minutes()),
        "{} minutes left",
        wait.num_minutes()
    );
    assert!(state.next["daily"] > now);
}

#[tokio::test]
async fn a_rescheduled_or_paused_job_does_not_catch_up() {
    let row = |id: &str| job(id, json!({"kind":"interval","everyMinutes":60}));
    let fixture = Fixture::new(json!([row("moved"), row("paused"), row("gone")])).await;
    drop(fixture.open());
    for id in ["moved", "paused", "gone"] {
        fixture.shift(id, -600);
    }
    let mut moved = row("moved");
    moved["trigger"]["everyMinutes"] = json!(30);
    let mut paused = row("paused");
    paused["enabled"] = json!(false);
    std::fs::write(
        fixture.directory.path().join("jobs.json"),
        json!({"jobs":[moved, paused]}).to_string(),
    )
    .unwrap();
    let (service, _inbox) = fixture.open();
    assert!(service.due(Utc::now()).is_empty());
}

#[tokio::test]
async fn a_run_the_stop_cut_short_is_recorded_as_failed_once() {
    let once = json!({"kind":"once","once":"2026-01-01T00:00:00Z"});
    let fixture = Fixture::new(json!([job("once", once)])).await;
    let (service, _inbox) = fixture.open();
    assert_eq!(ids(service.due(Utc::now())), ["once"]);
    let started = fixture.state()["running"]["once"].clone();
    assert!(started.is_i64(), "the start is on disk before the run");
    drop(service);
    for _ in 0..2 {
        let (service, _inbox) = fixture.open();
        let state = service.state.lock().unwrap();
        let runs = &state.history["once"];
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "error");
        assert_eq!(json!(runs[0].started_at), started);
        assert!(runs[0].detail.contains("interrupted"));
        assert!(state.running.is_empty());
    }
    assert_eq!(fixture.state()["running"], json!({}));
}

#[tokio::test]
async fn an_unreadable_spec_does_not_lose_what_the_last_hub_left() {
    let fixture = Fixture::new(json!([job("daily", json!({"kind":"daily","at":"03:00"}))])).await;
    drop(fixture.open());
    fixture.shift("daily", -24 * 60);
    let spec = fixture.directory.path().join("jobs.json");
    let good = std::fs::read(&spec).unwrap();
    std::fs::write(&spec, "{ half an edit").unwrap();
    let (service, _inbox) = fixture.open();
    assert!(service.due(Utc::now()).is_empty());
    std::fs::write(&spec, good).unwrap();
    assert_eq!(ids(service.due(Utc::now())), ["daily"]);
}

#[tokio::test]
async fn a_job_calling_a_removed_method_can_be_turned_off_but_not_on() {
    let mut old = job("old", json!({"kind":"interval","everyMinutes":60}));
    old["action"]["call"]["method"] = json!("usage.pacingSchedule");
    let fixture = Fixture::new(json!([old])).await;
    let (service, _inbox) = fixture.open();
    let mut listed = service.list(&hub_owner()).unwrap()["jobs"][0].clone();
    assert!(!listed["problems"].as_array().unwrap().is_empty());
    listed["enabled"] = json!(false);
    let saved = service.upsert(&hub_owner(), listed.clone()).unwrap();
    assert_eq!(saved["enabled"], false);
    assert!(service.state.lock().unwrap().next.is_empty());
    listed["enabled"] = json!(true);
    assert!(service.upsert(&hub_owner(), listed.clone()).is_err());
    // Turned off, but with another call that does not exist either.
    listed["enabled"] = json!(false);
    listed["action"]["call"]["params"] = json!({"changed":true});
    assert!(service.upsert(&hub_owner(), listed).is_err());
}

#[tokio::test]
async fn clients_are_told_when_a_run_starts_and_ends() {
    let mut options = Options::default().handler("fixture", |_, _| async move { Ok(json!(1)) });
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    std::fs::write(
        &path,
        json!({"jobs":[job("manual", json!({"kind":"manual"}))]}).to_string(),
    )
    .unwrap();
    options.jobs_file = Some(path);
    let hub = crate::Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let client = Client::connect(&hub.handle()).await.unwrap();
    let mut events = client.events();
    client
        .topics([workspacer_kernel::events::JOBS_CHANGED.to_owned()].into())
        .await
        .unwrap();
    client
        .call("jobs.run", json!({"id":"manual"}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.unwrap();
            assert_eq!(event.data, Some(json!({})));
            let list = client.call("jobs.list", json!({})).await.unwrap();
            if list["jobs"][0]["lastRun"]["status"] == "ok" {
                assert!(list["jobs"][0].get("running").is_none());
                break;
            }
        }
    })
    .await
    .expect("the end of the run is announced");
    hub.shutdown().unwrap();
}
