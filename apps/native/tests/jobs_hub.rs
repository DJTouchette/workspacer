#![cfg(feature = "rust-hub")]
//! The Jobs view's reads and owner writes against a real, isolated Rust hub:
//! list, approve a proposed change, pause, run now, history and remove.
use serde_json::json;
use std::{sync::Arc, time::Duration};
use wks_native::{
    controller::{Command, Controller, View},
    embedded::{EmbeddedBackend, Mode, RustOptions},
    fleet::requests::JobAction,
    fleet::{
        jobs,
        state::{JobList, RunList},
    },
    requests::{FleetRequest, Policy, Slot},
};

async fn run<T>(
    controller: &Controller,
    request: FleetRequest,
    slot: fn(&View) -> &Slot<T, FleetRequest>,
) -> Slot<T, FleetRequest> {
    let key = request.key();
    let mut views = controller.views.clone();
    let before = slot(&views.borrow()).number;
    controller
        .command(Command::Request(request.into()))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let view: Arc<View> = views.borrow_and_update().clone();
            let state = slot(&view);
            if state.request.is_some() && !state.loading && state.number > before {
                return state.clone();
            }
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{key} never completed"))
}

fn job_rows(slot: &Slot<JobList, FleetRequest>) -> Vec<jobs::Job> {
    slot.value
        .as_deref()
        .map(|l| l.0.clone())
        .unwrap_or_default()
}

fn run_rows(slot: &Slot<RunList, FleetRequest>) -> Vec<jobs::Run> {
    slot.value
        .as_deref()
        .map(|l| l.0.clone())
        .unwrap_or_default()
}

#[tokio::test]
async fn jobs_view_reads_and_owner_writes_round_trip_through_the_hub() {
    let root = std::env::temp_dir().join(format!(
        "wks-native-jobs-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut options = RustOptions::isolated(root.join("state")).unwrap();
    options.home_dir = root.join("home");
    std::fs::create_dir(&options.home_dir).unwrap();
    options.usage_poll_on_boot = Some(false);
    // What an agent leaves behind: a job, and a proposed change to it.
    std::fs::create_dir_all(&options.data_dir).unwrap();
    std::fs::write(
        options.data_dir.join("jobs.json"),
        json!({"jobs":[
            {"id":"job","name":"Echo","enabled":true,"trigger":{"kind":"manual"},
             "action":{"kind":"shell","shell":{"command":"echo one"}}},
            {"id":"change","name":"Echo twice","enabled":false,"proposedBy":"helper",
             "replaces":"job","trigger":{"kind":"manual"},
             "action":{"kind":"shell","shell":{"command":"echo two"}}}
        ]})
        .to_string(),
    )
    .unwrap();

    let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
    tokio::time::timeout(Duration::from_secs(30), host.ready())
        .await
        .unwrap()
        .unwrap();
    let controller = host.controller();
    let mut views = controller.views.clone();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !views.borrow_and_update().shell.connected {
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap();

    let listed = run(&controller, FleetRequest::Jobs, |v| &v.fleet.jobs).await;
    assert_eq!(listed.error, None);
    let rows = job_rows(&listed);
    assert_eq!(rows.len(), 2);
    assert!(rows[0].change(), "the waiting proposal comes first");

    let approved = run(
        &controller,
        FleetRequest::JobAction(JobAction::Save(rows[0].approval())),
        |v| &v.fleet.job_action,
    )
    .await;
    assert_eq!(approved.error, None);
    let rows = job_rows(&approved);
    assert_eq!(rows.len(), 1, "the proposal row is consumed");
    assert_eq!(
        (rows[0].id.as_str(), rows[0].name.as_str()),
        ("job", "Echo twice")
    );
    assert_eq!(rows[0].action_summary(), "$ echo two");
    assert!(rows[0].enabled);

    let started = run(
        &controller,
        FleetRequest::JobAction(JobAction::Run("job".into())),
        |v| &v.fleet.job_action,
    )
    .await;
    assert_eq!(started.error, None);
    let history = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let state = run(
                &controller,
                FleetRequest::JobHistory { id: "job".into() },
                |v| &v.fleet.history,
            )
            .await;
            let runs = run_rows(&state);
            if !runs.is_empty() {
                return runs;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(history[0].label(), "ok");
    // Every job's runs together, each saying which job it was.
    let all = run_rows(&run(&controller, FleetRequest::JobRuns, |v| &v.fleet.runs).await);
    assert_eq!(all.first().map(|r| r.job_id.as_str()), Some("job"));

    let paused = run(
        &controller,
        FleetRequest::JobAction(JobAction::Save(rows[0].with_enabled(false))),
        |v| &v.fleet.job_action,
    )
    .await;
    assert!(!job_rows(&paused)[0].enabled);

    let removed = run(
        &controller,
        FleetRequest::JobAction(JobAction::Remove("job".into())),
        |v| &v.fleet.job_action,
    )
    .await;
    assert!(job_rows(&removed).is_empty());
    host.shutdown().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
