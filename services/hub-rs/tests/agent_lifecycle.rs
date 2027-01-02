use anyhow::bail;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use workspacer_hub::services::{
    launch::agent_lifecycle::{
        Forgotten, LaunchEngine, LaunchPreparation, Lifecycle, Operation, Phase,
    },
    launch::spawn_plan,
};

#[derive(Default)]
struct Fake {
    events: Mutex<Vec<String>>,
    live_rows: Mutex<Vec<Value>>,
    fail_spawn: AtomicBool,
    hang_prepare: AtomicBool,
    fail_revoke: AtomicBool,
    pause: tokio::sync::Notify,
    paused: AtomicBool,
}
impl LaunchPreparation for Fake {
    fn prepare<'a>(&'a self, _: &'a mut spawn_plan::Plan, _: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            self.events.lock().unwrap().push("prepare".into());
            if self.hang_prepare.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            Ok(())
        })
    }
    fn revoke<'a>(&'a self, _: &'a str, _: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            self.events.lock().unwrap().push("revoke".into());
            if self.fail_revoke.load(Ordering::SeqCst) {
                bail!("disk unavailable")
            }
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
            self.events.lock().unwrap().push("spawn".into());
            if self.paused.load(Ordering::SeqCst) {
                self.pause.notified().await;
            }
            if self.fail_spawn.load(Ordering::SeqCst) {
                bail!("provider refused")
            }
            Ok(json!({"session_id":plan.session_id,"first_message_queued":true}))
        })
    }
    fn stop<'a>(&'a self, _: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            self.events.lock().unwrap().push("stop".into());
            Ok(())
        })
    }
}
fn plan(home: &std::path::Path) -> spawn_plan::Plan {
    spawn_plan::resolve(&json!({"cwd":home,"message":"hello","label":"worker","parentSessionId":"parent","role":"reviewer"}), &json!({}), None, home, "child", false).unwrap()
}
#[tokio::test]
async fn launch_persists_attribution_before_provider_and_survives_waiter_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    fake.paused.store(true, Ordering::SeqCst);
    let journal = dir.path().join("launch.json");
    let service = Lifecycle::open(journal.clone(), fake.clone(), fake.clone()).unwrap();
    let launch = {
        let s = service.clone();
        let p = plan(dir.path());
        tokio::spawn(async move { s.launch(p).await })
    };
    for _ in 0..1000 {
        if fake.events.lock().unwrap().contains(&"spawn".into()) {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(service.records()["child"].phase, Phase::Preparing);
    assert_eq!(
        Lifecycle::open(journal, fake.clone(), fake.clone())
            .unwrap()
            .records()["child"]
            .metadata["parentSessionId"],
        "parent"
    );
    launch.abort();
    fake.pause.notify_one();
    for _ in 0..1000 {
        if service.records()["child"].phase == Phase::Running {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        service.records()["child"].receipt.as_ref().unwrap()["messageQueued"],
        true
    );
    let row =
        service.enrich(json!({"sessionId":"child","mode":"input","settings":{"observed":true}}));
    assert_eq!(row["label"], "worker");
    assert_eq!(row["settings"]["observed"], true);
    assert_eq!(
        service.enrich(json!({"sessionId":"child","hub":"remote"}))["label"],
        Value::Null
    );
}
#[tokio::test]
async fn failed_launch_retains_retryable_revocation_and_fences_old_teardown() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    fake.fail_spawn.store(true, Ordering::SeqCst);
    fake.fail_revoke.store(true, Ordering::SeqCst);
    let service =
        Lifecycle::open(dir.path().join("launch.json"), fake.clone(), fake.clone()).unwrap();
    assert!(
        service
            .launch(plan(dir.path()))
            .await
            .unwrap_err()
            .to_string()
            .contains("cleanup")
    );
    let first = service.records()["child"].clone();
    assert!(first.revocation_pending);
    assert!(service.launch(plan(dir.path())).await.is_err());
    fake.fail_revoke.store(false, Ordering::SeqCst);
    assert!(service.stopped("child", &first.generation).await.unwrap());
    fake.fail_spawn.store(false, Ordering::SeqCst);
    service.launch(plan(dir.path())).await.unwrap();
    assert!(!service.stopped("child", &first.generation).await.unwrap());
    let second = service.records()["child"].clone();
    assert_eq!(second.phase, Phase::Running);
    assert!(service.stopped("child", &second.generation).await.unwrap());
    let count = fake.events.lock().unwrap().len();
    assert!(service.stopped("child", &second.generation).await.unwrap());
    assert_eq!(fake.events.lock().unwrap().len(), count);
}
#[tokio::test]
async fn invalid_cwd_has_no_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service =
        Lifecycle::open(dir.path().join("launch.json"), fake.clone(), fake.clone()).unwrap();
    let mut p = plan(dir.path());
    p.request["cwd"] = json!(dir.path().join("absent"));
    assert!(service.launch(p).await.is_err());
    assert!(fake.events.lock().unwrap().is_empty());
    assert!(service.records().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn embedded_engine_launch_and_authoritative_stop_reconciliation() {
    let _engine = crate::ENGINE.lock().await;
    use claudemon::daemon::{
        ServeConfig,
        embedded::{EmbeddedDaemon, Options as EngineOptions},
    };
    let dir = tempfile::tempdir().unwrap();
    let mut engine = EmbeddedDaemon::start_with_options(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: dir.path().join("daemon.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
    )
    .unwrap();
    engine.ready().await.unwrap();
    let engine_client = Arc::new(engine.client());
    let preparation = Arc::new(Fake::default());
    let service = Lifecycle::open(
        dir.path().join("journal.json"),
        engine_client.clone(),
        preparation.clone(),
    )
    .unwrap();
    let mut p = plan(dir.path());
    // A local shell fixture exercises the real PTY admission/registration/reaper;
    // no provider CLI, credentials, network model, or billable work is involved.
    p.endpoint = "/sessions/spawn".into();
    p.request =
        json!({"session_id":"child","cwd":dir.path(),"argv":["/bin/sh", "-c", "exec sleep 120"]});
    let receipt = service.launch(p).await.unwrap();
    assert_eq!(receipt["sessionId"], "child");
    service.reconcile().await.unwrap();
    assert_eq!(service.records()["child"].phase, Phase::Running);
    engine_client.stop("child").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            service.reconcile().await.unwrap();
            if service.records()["child"].phase == Phase::Stopped {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(!service.records()["child"].revocation_pending);
    engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn existing_engine_identity_is_rejected_before_rotating_its_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    fake.live_rows
        .lock()
        .unwrap()
        .push(json!({"session_id":"child","mode":"input"}));
    let service =
        Lifecycle::open(dir.path().join("journal.json"), fake.clone(), fake.clone()).unwrap();
    assert!(
        service
            .launch(plan(dir.path()))
            .await
            .unwrap_err()
            .to_string()
            .contains("already live")
    );
    assert!(service.records().is_empty());
    assert!(fake.events.lock().unwrap().is_empty());
}

#[tokio::test]
async fn close_interrupts_hung_preparation_and_revokes_before_returning() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    fake.hang_prepare.store(true, Ordering::SeqCst);
    let service =
        Lifecycle::open(dir.path().join("launch.json"), fake.clone(), fake.clone()).unwrap();
    let launch = {
        let service = service.clone();
        let plan = plan(dir.path());
        tokio::spawn(async move { service.launch(plan).await })
    };
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if fake.events.lock().unwrap().contains(&"prepare".to_owned()) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), service.close())
        .await
        .unwrap();
    assert!(
        launch
            .await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("closing")
    );
    assert_eq!(*fake.events.lock().unwrap(), vec!["prepare", "revoke"]);
    assert!(!service.records()["child"].engine_attempted);
}

#[tokio::test]
async fn manual_parent_transfer_updates_live_and_pending_but_preserves_ended_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("launch.json");
    let mut records = serde_json::Map::new();
    for (id, phase) in [
        ("live", "running"),
        ("pending", "preparing"),
        ("ended", "stopped"),
        ("successor", "running"),
    ] {
        records.insert(id.into(),json!({"generation":id,"provider":"claude","cwd":dir.path(),"metadata":{"parentSessionId":"old"},"phase":phase,"revocationPending":false,"receipt":null}));
    }
    std::fs::write(&path, serde_json::to_vec(&records).unwrap()).unwrap();
    let fake = Arc::new(Fake::default());
    let service = Lifecycle::open(path.clone(), fake.clone(), fake.clone()).unwrap();
    assert_eq!(
        service
            .reparent_current_children(
                "old",
                "successor",
                &["live".into(), "successor".into()].into()
            )
            .await
            .unwrap(),
        ["live", "pending"]
    );
    let reopened = Lifecycle::open(path, fake.clone(), fake).unwrap();
    for id in ["live", "pending"] {
        assert_eq!(
            reopened.records()[id].metadata["parentSessionId"],
            "successor"
        );
    }
    for id in ["ended", "successor"] {
        assert_eq!(reopened.records()[id].metadata["parentSessionId"], "old");
    }
}

#[tokio::test]
async fn confirmed_live_controls_are_generation_fenced_and_cannot_change_authority() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let path = dir.path().join("launch.json");
    let service = Lifecycle::open(path.clone(), fake.clone(), fake.clone()).unwrap();
    let mut requested = plan(dir.path());
    requested.metadata["settings"]["effort"] = json!("low");
    service.launch(requested).await.unwrap();
    let generation = service.records()["child"].generation.clone();
    assert!(
        service
            .enrich(json!({"sessionId":"child"}))
            .get("liveEffort")
            .is_none()
    );
    let patch = json!({"settings":{"model":"confirmed-model","effort":"high","permissionMode":"plan","launchIntegrationId":"forged"},"requestedSelection":{"model":"confirmed-model"},"livePermissionMode":"plan","isWakeTarget":true,"parentSessionId":"forged"});
    assert!(
        !service
            .note_live_control("child", "stale", &patch)
            .await
            .unwrap()
    );
    assert!(
        service
            .enrich(json!({"sessionId":"child"}))
            .get("liveEffort")
            .is_none(),
        "a stale acknowledgement must not become a live observation"
    );
    assert!(
        service
            .note_live_control("child", &generation, &patch)
            .await
            .unwrap()
    );
    let row = service.enrich(json!({"sessionId":"child"}));
    assert_eq!(row["settings"]["model"], "confirmed-model");
    assert_eq!(row["liveEffort"], "high");
    // Fresh daemon snapshots do not carry the host's control acknowledgement.
    let next = service.enrich(json!({"sessionId":"child","mode":"input"}));
    assert_eq!(next["liveEffort"], "high");
    assert_eq!(row["livePermissionMode"], "plan");
    assert_eq!(row["parentSessionId"], "parent");
    assert!(row["settings"]["launchIntegrationId"].is_null());
    assert_ne!(row["isWakeTarget"], true);
    assert_eq!(
        Lifecycle::open(path.clone(), fake.clone(), fake.clone())
            .unwrap()
            .records()["child"]
            .metadata["requestedSelection"]["model"],
        "confirmed-model"
    );
    let restored = Lifecycle::open(path, fake.clone(), fake).unwrap();
    assert_eq!(
        restored.enrich(json!({"sessionId":"child"}))["liveEffort"],
        "high"
    );
    service.stopped("child", &generation).await.unwrap();
    assert!(
        !service
            .note_live_control("child", &generation, &patch)
            .await
            .unwrap()
    );
    service.close().await;
    assert!(
        !service
            .note_live_control("child", &generation, &patch)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn launch_metadata_reaches_durable_metadata_and_public_projection() {
    let root = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let journal = root.path().join("launch.json");
    let service = Lifecycle::open(journal.clone(), fake.clone(), fake.clone()).unwrap();
    for (id, role) in [("worker", json!("implementer")), ("plain", Value::Null)] {
        let mut params =
            json!({"cwd":root.path(),"label":"Worker","parentSessionId":"boss","manager":true});
        if !role.is_null() {
            params["role"] = role;
        }
        let plan = spawn_plan::resolve(&params, &json!({}), None, root.path(), id, false).unwrap();
        service.launch(plan).await.unwrap();
        let raw = json!({"session_id":id,"mode":"input"});
        let row = service.enrich(raw.clone());
        let restored = Lifecycle::open(journal.clone(), fake.clone(), fake.clone())
            .unwrap()
            .enrich(raw);
        for row in [&row, &restored] {
            assert!(row.get("routing").is_none());
            assert_eq!(row["mode"], "input");
            assert_eq!(row["label"], "Worker");
            assert_eq!(row["parentSessionId"], "boss");
            assert_eq!(row["isWakeTarget"], true);
        }
    }
    let unknown = json!({"session_id":"unwatched","cwd":"/elsewhere","mode":"input"});
    assert_eq!(service.enrich(unknown.clone()), unknown);
    service.close().await;
}

#[tokio::test]
async fn launch_permission_truth_agrees_across_result_projection_and_reopen_without_claiming_unknowns()
 {
    let root = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let journal = root.path().join("launch.json");
    let service = Lifecycle::open(journal.clone(), fake.clone(), fake.clone()).unwrap();
    let cases = [
        ("claude", "pty", false, "", "default"),
        ("claude", "pty", false, "plan", "plan"),
        ("claude", "stream", false, "plan", "plan"),
        ("claude", "stream", false, "acceptEdits", "acceptEdits"),
        ("claude", "pty", true, "", "bypassPermissions"),
        ("claude", "stream", true, "plan", "bypassPermissions"),
        // Provider mode and the skip receipt are different facts.
        (
            "claude",
            "stream",
            false,
            "bypassPermissions",
            "bypassPermissions",
        ),
        ("codex", "stream", false, "plan", "ask"),
        ("codex", "stream", true, "", "yolo"),
        ("copilot", "stream", true, "", "yolo"),
        ("copilot", "stream", false, "", "ask"),
    ];
    for (index, (provider, transport, skip, mode, expected)) in cases.into_iter().enumerate() {
        let id = format!("truth-{index}");
        let plan=spawn_plan::resolve(&json!({"cwd":root.path(),"provider":provider,"transport":transport,"skipPermissions":skip,"permissionMode":mode,"yoloGranted":true,"label":"Worker","parentSessionId":"boss"}),&json!({}),None,root.path(),&id,false).unwrap();
        assert_eq!(plan.full_access, skip);
        let receipt = service.launch(plan).await.unwrap();
        assert_eq!(receipt["fullAccess"], skip);
        for owner in [
            &service,
            &Lifecycle::open(journal.clone(), fake.clone(), fake.clone()).unwrap(),
        ] {
            let row = owner.enrich(json!({"session_id":id,"mode":"input"}));
            assert_eq!(
                row["settings"]["permissionMode"], expected,
                "{provider}/{transport}/{skip}/{mode}"
            );
            assert_eq!(row["settings"]["bypassAvailable"], skip);
            assert_eq!(row["label"], "Worker");
            assert_eq!(row["parentSessionId"], "boss");
            assert_eq!(row["mode"], "input");
        }
    }
    let unknown = service.enrich(json!({"sessionId":"unwatched"}));
    assert!(unknown.get("settings").is_none());
    assert!(unknown.get("livePermissionMode").is_none());
    service.close().await;
}

#[tokio::test]
async fn reused_identity_drops_stale_live_permission_and_fences_old_acknowledgments() {
    let root = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service = Lifecycle::open(root.path().join("launch.json"), fake.clone(), fake).unwrap();
    let make_plan = |skip| {
        spawn_plan::resolve(&json!({"cwd":root.path(),"provider":"claude","transport":"stream","skipPermissions":skip,"modelIdentity":"opus","contextWindow":1000000,"effort":"high","label":"Worker","parentSessionId":"boss","manager":true}),&json!({}),None,root.path(),"same",false).unwrap()
    };
    service.launch(make_plan(false)).await.unwrap();
    let first = service.records()["same"].generation.clone();
    assert!(service.note_live_control("same",&first,&json!({"settings":{"permissionMode":"plan","model":"opus","effort":"high"},"livePermissionMode":"plan"})).await.unwrap());
    let live = service.enrich(json!({"sessionId":"same"}));
    assert_eq!(live["livePermissionMode"], "plan");
    assert_eq!(live["settings"]["permissionMode"], "plan");
    service.stopped("same", &first).await.unwrap();
    let plan = make_plan(true);
    assert_eq!(plan.request["model_identity"], "opus");
    assert_eq!(plan.request["context_window"], 1000000);
    assert_eq!(plan.request["effort"], "high");
    service.launch(plan).await.unwrap();
    let second = service.records()["same"].generation.clone();
    assert_ne!(first, second);
    let relaunched = service.enrich(json!({"sessionId":"same"}));
    assert!(relaunched.get("livePermissionMode").is_none());
    assert_eq!(
        relaunched["settings"]["permissionMode"],
        "bypassPermissions"
    );
    assert_eq!(relaunched["settings"]["bypassAvailable"], true);
    assert_eq!(relaunched["label"], "Worker");
    assert_eq!(relaunched["parentSessionId"], "boss");
    assert_eq!(relaunched["isWakeTarget"], true);
    assert!(
        !service
            .note_live_control(
                "same",
                &first,
                &json!({"settings":{"permissionMode":"default"},"livePermissionMode":"default"})
            )
            .await
            .unwrap()
    );
    assert!(
        service
            .note_live_control(
                "same",
                &second,
                &json!({"settings":{"permissionMode":"plan"},"livePermissionMode":"plan"})
            )
            .await
            .unwrap()
    );
    let current = service.enrich(json!({"sessionId":"same"}));
    assert_eq!(current["livePermissionMode"], "plan");
    assert_eq!(current["settings"]["permissionMode"], "plan");
    assert_eq!(current["settings"]["bypassAvailable"], true);
    service.close().await;
}

#[tokio::test]
async fn automatic_titles_are_opt_in_generation_fenced_and_never_beat_a_user_label() {
    use workspacer_hub::services::sessions::snapshots::with_auto_title;
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let path = dir.path().join("launch.json");
    let service = Lifecycle::open(path.clone(), fake.clone(), fake.clone()).unwrap();
    let resolve = |params: Value, id: &str| {
        spawn_plan::resolve(&params, &json!({}), None, dir.path(), id, false)
    };
    // Opt-in with no label owes a title; the opening request stays private.
    let owed = resolve(
        json!({"cwd":dir.path(),"message":"  fix the login redirect  ","autoTitle":true}),
        "owed",
    )
    .unwrap();
    assert_eq!(owed.metadata["autoTitle"]["state"], "pending");
    service.launch(owed).await.unwrap();
    // A launch label is the user's name: nothing is owed even with opt-in.
    let named = resolve(
        json!({"cwd":dir.path(),"message":"x","label":"Mine","autoTitle":true}),
        "named",
    )
    .unwrap();
    assert!(named.metadata.get("autoTitle").is_none());
    // Without opt-in nothing is owed either (e.g. MCP launches).
    assert!(
        resolve(json!({"cwd":dir.path(),"message":"x"}), "plain")
            .unwrap()
            .metadata
            .get("autoTitle")
            .is_none()
    );
    assert!(resolve(json!({"cwd":dir.path(),"autoTitle":"yes"}), "bad").is_err());

    let generation = service.records()["owed"].generation.clone();
    let (pending_generation, provider, prompt) = service.auto_title_pending("owed").unwrap();
    assert_eq!(
        (
            pending_generation.as_str(),
            provider.as_str(),
            prompt.as_str()
        ),
        (generation.as_str(), "claude", "fix the login redirect")
    );
    let snapshot = service.enrich(json!({"sessionId":"owed"}));
    assert_eq!(snapshot["autoTitle"], json!({"state":"pending"}));
    assert!(with_auto_title(snapshot).get("label").is_none());

    let title = json!({"state":"titled","title":"Fix login redirect","source":"model","provider":"codex","model":"gpt-5.4-mini"});
    // A late result for another launch generation is dropped.
    assert!(
        !service
            .note_auto_title("owed", "stale", title.clone())
            .await
            .unwrap()
    );
    assert!(service.auto_title_pending("owed").is_some());
    assert!(
        service
            .note_auto_title("owed", &generation, title.clone())
            .await
            .unwrap()
    );
    // Recorded once: a second (retried/duplicate) result cannot overwrite it.
    assert!(
        !service
            .note_auto_title(
                "owed",
                &generation,
                json!({"state":"titled","title":"Other"})
            )
            .await
            .unwrap()
    );
    assert!(service.auto_title_pending("owed").is_none());
    let row = with_auto_title(service.enrich(json!({"sessionId":"owed"})));
    assert_eq!(row["label"], "Fix login redirect");
    assert_eq!(row["autoTitle"]["source"], "model");
    // Survives a hub restart through the journal.
    let reopened = Lifecycle::open(path, fake.clone(), fake).unwrap();
    assert_eq!(
        with_auto_title(reopened.enrich(json!({"sessionId":"owed"})))["label"],
        "Fix login redirect"
    );
    // Any name a person gave (a cwd rename or launch label) outranks it, and
    // a peer hub's row is never re-labelled from this journal.
    assert_eq!(
        with_auto_title(json!({"label":"Renamed","autoTitle":{"title":"Auto"}}))["label"],
        "Renamed"
    );
    assert_eq!(
        with_auto_title(json!({"hub":"peer","autoTitle":{"title":"Auto"}})).get("label"),
        None
    );
}
#[tokio::test]
async fn the_lookout_role_is_a_top_level_row_flag_and_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let journal = dir.path().join("launch.json");
    let service = Lifecycle::open(journal.clone(), fake.clone(), fake.clone()).unwrap();
    // The Lookout runs only on the stream transport.
    let mut plan = spawn_plan::resolve(
        &json!({"cwd":dir.path(),"transport":"stream","label":"Juno"}),
        &json!({}),
        None,
        dir.path(),
        "child",
        false,
    )
    .unwrap();
    spawn_plan::lookout_role(&mut plan, "Juno").unwrap();
    service.launch(plan).await.unwrap();
    let row = service.enrich(json!({"sessionId":"child","mode":"input"}));
    assert_eq!(row["lookout"], true);
    assert_eq!(row["isWakeTarget"], false);
    let restored = Lifecycle::open(journal, fake.clone(), fake.clone()).unwrap();
    assert_eq!(
        restored.enrich(json!({"sessionId":"child"}))["lookout"],
        true
    );
}
/// What the journal file holds for `session`, read as a restart would.
fn on_disk(journal: &std::path::Path, session: &str) -> Option<Value> {
    let bytes = std::fs::read(journal).ok()?;
    let rows: Value = serde_json::from_slice(&bytes).unwrap();
    rows.get(session).cloned()
}
async fn until_event(fake: &Fake, event: &str) {
    for _ in 0..1000 {
        if fake.events.lock().unwrap().iter().any(|e| e == event) {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("{event} never happened");
}
#[tokio::test]
async fn only_a_launch_with_admission_evidence_is_journaled_before_preparation() {
    for evidence in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake::default());
        fake.hang_prepare.store(true, Ordering::SeqCst);
        let journal = dir.path().join("launch.json");
        let service = Lifecycle::open(journal.clone(), fake.clone(), fake.clone()).unwrap();
        let mut plan = plan(dir.path());
        if evidence {
            plan.metadata["dispatchAdmission"] = json!({"sessionId":"child"});
        }
        let launch = {
            let service = service.clone();
            tokio::spawn(async move { service.launch(plan).await })
        };
        until_event(&fake, "prepare").await;
        // Either way the launch is visible to this hub while it prepares.
        assert_eq!(service.record("child").unwrap().phase, Phase::Preparing);
        // Only the one a restart has bookkeeping to replay for is on disk.
        assert_eq!(on_disk(&journal, "child").is_some(), evidence);
        service.close().await;
        assert!(launch.await.unwrap().is_err());
        // The failure is journaled for both.
        assert_eq!(on_disk(&journal, "child").unwrap()["phase"], "failed");
    }
}
#[tokio::test]
async fn every_launch_is_journaled_before_the_engine_is_asked() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    fake.paused.store(true, Ordering::SeqCst);
    let journal = dir.path().join("launch.json");
    let service = Lifecycle::open(journal.clone(), fake.clone(), fake.clone()).unwrap();
    let launch = {
        let (service, plan) = (service.clone(), plan(dir.path()));
        tokio::spawn(async move { service.launch(plan).await })
    };
    until_event(&fake, "spawn").await;
    let row = on_disk(&journal, "child").unwrap();
    assert_eq!(row["phase"], "preparing");
    assert_eq!(row["engineAttempted"], true);
    assert_eq!(row["revocationPending"], true);
    fake.pause.notify_one();
    launch.await.unwrap().unwrap();
    assert_eq!(on_disk(&journal, "child").unwrap()["phase"], "running");
}
#[tokio::test]
async fn settling_a_dispatch_is_one_write_and_none_when_nothing_changes() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let journal = dir.path().join("launch.json");
    let service = Lifecycle::open(journal.clone(), fake.clone(), fake.clone()).unwrap();
    let mut plan = plan(dir.path());
    plan.metadata["launchOperationId"] = json!("op");
    plan.metadata["dispatchAdmission"] = json!({"sessionId":"child"});
    plan.metadata["workflowReservationToken"] = json!("token");
    service.launch(plan).await.unwrap();
    // A write is the file coming back.
    let written = |journal: &std::path::Path| journal.exists();
    std::fs::remove_file(&journal).unwrap();
    assert!(
        service
            .settle_dispatch("child", "other", None, true)
            .await
            .is_err()
    );
    assert!(!written(&journal));
    // The receipt is bound and the evidence dropped together.
    service
        .settle_dispatch(
            "child",
            "op",
            Some(&json!({"taskId":"task","dispatchId":"dispatch"})),
            true,
        )
        .await
        .unwrap();
    let row = on_disk(&journal, "child").unwrap();
    assert_eq!(row["metadata"]["taskId"], "task");
    assert_eq!(row["receipt"]["dispatchId"], "dispatch");
    assert!(row["metadata"].get("dispatchAdmission").is_none());
    assert!(row["metadata"].get("workflowReservationToken").is_none());
    // Nothing left to drop: a resume's settle, and a repeated one, cost nothing.
    std::fs::remove_file(&journal).unwrap();
    service.finish_dispatch("child", "op").await.unwrap();
    service
        .settle_dispatch("child", "op", None, true)
        .await
        .unwrap();
    assert!(!written(&journal));
    assert_eq!(service.record("child").unwrap().metadata["taskId"], "task");
}

/// The session observer reconciles from the loop that publishes every
/// session's snapshots: a launch in progress must not hold it there, and the
/// reconcile still runs, ahead of anything asked for later.
#[tokio::test]
async fn a_reconcile_asked_for_during_a_launch_does_not_wait_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service =
        Lifecycle::open(dir.path().join("launch.json"), fake.clone(), fake.clone()).unwrap();
    service.launch(plan(dir.path())).await.unwrap();
    // "child" has stopped (no live row) and its credential awaits revocation.
    assert!(service.records()["child"].revocation_pending);
    fake.events.lock().unwrap().clear();
    fake.paused.store(true, Ordering::SeqCst);
    let other = {
        let (service, mut plan) = (service.clone(), plan(dir.path()));
        plan.session_id = "other".into();
        plan.request["session_id"] = json!("other");
        tokio::spawn(async move { service.launch(plan).await })
    };
    while !fake.events.lock().unwrap().contains(&"spawn".into()) {
        tokio::task::yield_now().await;
    }
    for _ in 0..3 {
        tokio::time::timeout(std::time::Duration::from_secs(1), service.reconcile_soon())
            .await
            .expect("waited behind the launch")
            .unwrap();
    }
    assert!(service.records()["child"].revocation_pending);
    // A resume of the stopped session, asked for next, queues behind it.
    fake.paused.store(false, Ordering::SeqCst);
    let resume = {
        let (service, plan) = (service.clone(), plan(dir.path()));
        tokio::spawn(async move { service.launch(plan).await })
    };
    fake.pause.notify_one();
    other.await.unwrap().unwrap();
    resume.await.unwrap().unwrap();
    let events = fake.events.lock().unwrap().clone();
    let revokes = events.iter().filter(|e| *e == "revoke").count();
    // One for "child", one for "other" (the fake lists no live rows): the
    // three requests were one reconcile.
    assert_eq!(revokes, 2, "{events:?}");
    assert_eq!(service.records()["child"].phase, Phase::Running);
}

/// Each record's JSON is kept between writes: what is written must still be
/// the whole journal as it now stands, in the format it is read back from.
#[tokio::test]
async fn the_journal_file_is_every_current_record_after_each_change() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let journal = dir.path().join("launch.json");
    let service = Lifecycle::open(journal.clone(), fake.clone(), fake.clone()).unwrap();
    let written = |service: &Lifecycle| {
        let bytes = std::fs::read(&journal).unwrap();
        let records: std::collections::BTreeMap<_, _> = service
            .records()
            .into_iter()
            .map(|(id, record)| (id, (*record).clone()))
            .collect();
        let mut whole = serde_json::to_vec(&records).unwrap();
        whole.push(b'\n');
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            String::from_utf8(whole).unwrap()
        );
    };
    for id in ["a", "b", "c"] {
        let mut plan = plan(dir.path());
        plan.session_id = id.into();
        plan.request["session_id"] = json!(id);
        service.launch(plan).await.unwrap();
        written(&service);
    }
    let live = ["a".to_owned(), "b".to_owned()].into();
    let moved = service
        .reparent_current_children("parent", "next", &live)
        .await
        .unwrap();
    assert_eq!(moved, ["a", "b"]);
    written(&service);
    let generation = service.generation("a").unwrap();
    assert!(service.stopped("a", &generation).await.unwrap());
    written(&service);
    let reopened = Lifecycle::open(journal.clone(), fake.clone(), fake).unwrap();
    assert_eq!(reopened.records()["a"].phase, Phase::Stopped);
    assert_eq!(reopened.records()["b"].metadata["parentSessionId"], "next");
}

/// A launch record as hubs before "forgotten" read it.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct OlderRecord {
    generation: String,
    provider: String,
    cwd: workspacer_kernel::ProjectPath,
    metadata: Value,
    phase: Phase,
    revocation_pending: bool,
    receipt: Option<Value>,
    #[serde(default)]
    engine_attempted: bool,
    #[serde(default)]
    definitive_rejection: bool,
}

/// A development version wrote how the task begins, not a hash of it.
#[tokio::test]
async fn an_agents_task_in_words_leaves_the_journal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.json");
    let hash = workspacer_hub::services::launch::agent_task::mark("count them");
    let record = |task: &str| {
        json!({"generation":"g","provider":"claude","cwd":dir.path(),"phase":"stopped","revocationPending":false,
            "receipt":null,"metadata":{"parentSessionId":"old","agentTask":task}})
    };
    let records = json!({"words":record("count them"),"hash":record(&hash),"other":record(&hash)});
    std::fs::write(&path, records.to_string()).unwrap();
    let fake = Arc::new(Fake::default());
    let service = Lifecycle::open(path.clone(), fake.clone(), fake).unwrap();
    let task = |id: &str| service.records()[id].metadata["agentTask"].clone();
    assert_eq!((task("words"), task("hash")), (Value::Null, json!(hash)));
    service.forget("other", vec![]).await.unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(!written.contains("count them"), "{written}");
}

#[tokio::test]
async fn a_deleted_sessions_record_says_nothing_but_that_its_id_was_used() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("data");
    std::fs::create_dir(&folder).unwrap();
    let journal = folder.join("launch.json");
    let fake = Arc::new(Fake::default());
    let service = Lifecycle::open(journal.clone(), fake.clone(), fake.clone()).unwrap();
    let mut requested = plan(dir.path());
    requested.metadata["lookout"] = json!(true);
    requested.metadata["settings"]["toolsAsk"] = json!(true);
    requested.metadata["autoTitle"] = json!({"state":"pending","prompt":"hello"});
    requested.metadata["forkedFrom"] =
        json!({"sessionId":"original","outside":{"transcript":"/t.jsonl","at":7}});
    service.launch(requested).await.unwrap();
    assert_eq!(service.copied_from("child"), Some(("original".into(), 7)));

    // It runs: nothing is touched.
    let live = json!({"session_id":"child","mode":"input"});
    fake.live_rows.lock().unwrap().push(live.clone());
    let before = on_disk(&journal, "child").unwrap();
    assert_eq!(
        service.forget("child", vec![]).await.unwrap(),
        Forgotten::Live
    );
    assert_eq!(on_disk(&journal, "child").unwrap(), before);
    fake.live_rows.lock().unwrap().clear();

    // It cannot be saved: it is all still there for the next try.
    std::fs::rename(&folder, dir.path().join("away")).unwrap();
    std::fs::write(&folder, "").unwrap();
    assert!(service.forget("child", vec![]).await.is_err());
    assert_eq!(service.record("child").unwrap().metadata["label"], "worker");
    std::fs::remove_file(&folder).unwrap();
    std::fs::rename(dir.path().join("away"), &folder).unwrap();
    let conversations = vec!["after-clear".to_owned()];
    let forgotten = service.forget("child", conversations).await.unwrap();
    assert_eq!(forgotten, Forgotten::Cleared);
    assert_eq!(
        service.forget("child", vec![]).await.unwrap(),
        Forgotten::Nothing
    );
    assert_eq!(
        service.forget("unknown", vec![]).await.unwrap(),
        Forgotten::Nothing
    );

    let bytes = std::fs::read(&journal).unwrap();
    let older: std::collections::BTreeMap<String, OlderRecord> =
        serde_json::from_slice(&bytes).unwrap();
    let record = &older["child"];
    assert_eq!(
        record.metadata,
        json!({"forgotten":true,"conversations":["after-clear"],"lookout":true,"settings":{"toolsAsk":true}})
    );
    assert_eq!((record.cwd.as_str(), &record.receipt), ("", &None));
    assert_eq!(record.phase, Phase::Stopped);
    assert!(!record.revocation_pending);

    let service = Lifecycle::open(journal, fake.clone(), fake.clone()).unwrap();
    assert!(service.contains("child") && service.session_ids().is_empty());
    let known = service.conversations();
    assert!(known.contains("child") && known.contains("after-clear"));
    assert_eq!(service.copied_from("child"), None);
    // Nothing late writes into it again.
    let generation = service.generation("child").unwrap();
    let patch = json!({"settings":{"model":"m"}});
    assert!(!service.note_label("child", "worker").await.unwrap());
    assert!(
        !service
            .note_next_start("child", &generation, &patch)
            .await
            .unwrap()
    );
    service
        .restore_launch("child", json!({"label":"worker"}))
        .await
        .unwrap();
    assert!(service.record("child").unwrap().forgotten());
    // The id started again is a session like any other.
    service.launch(plan(dir.path())).await.unwrap();
    assert!(!service.record("child").unwrap().forgotten());
    assert_eq!(service.session_ids(), ["child"]);
}

#[tokio::test]
async fn a_deleted_sessions_workflow_reservation_can_still_be_given_back() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let service =
        Lifecycle::open(dir.path().join("launch.json"), fake.clone(), fake.clone()).unwrap();
    let mut requested = plan(dir.path());
    requested.metadata["dispatchAdmission"] = json!({"title":"secret"});
    requested.metadata["launchOperationId"] = json!("operation");
    requested.metadata["workflowReservationToken"] = json!("token");
    requested.metadata["taskId"] = json!("task");
    service.launch(requested).await.unwrap();
    service.forget("child", vec![]).await.unwrap();
    let record = service.record("child").unwrap();
    assert!(!record.engine_attempted && record.receipt.is_none());
    assert_eq!(
        record.metadata,
        json!({"forgotten":true,"dispatchAdmission":{},"launchOperationId":"operation",
            "workflowReservationToken":"token","taskId":"task"})
    );
    // What recovery ends with.
    service.finish_dispatch("child", "operation").await.unwrap();
    let metadata = service.record("child").unwrap().metadata;
    assert!(metadata.get("dispatchAdmission").is_none());
}
