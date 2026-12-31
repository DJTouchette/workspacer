use serde_json::{Value, json};
use std::sync::Arc;
use workspacer_hub::services::{
    fleet::manager_replacements::ReplacementState, fleet::task_store::TaskStore,
};
fn operation() -> Value {
    json!({"operationId":uuid::Uuid::new_v4().to_string(),"sourceSessionId":"old","successorSessionId":"new","paneId":"pane","workspaceId":"workspace","phase":"preparing","createdAt":1,"updatedAt":1,"committed":false,"bound":false,"artifactPath":"/project/.workspacer/handoff.json","workerIds":["worker"],"taskIds":["task"],"deliveries":[],"launch":{"options":{"manager":true,"toolScope":"operator","cwd":"/project","provider":"codex","transport":"stream"},"grants":"identity"},"metadata":[{"sessionId":"old","cwd":"/project","isWakeTarget":true},{"sessionId":"worker","cwd":"/project","parentSessionId":"old"}],"signatures":{},"finishes":{}})
}
#[test]
fn transfer_intent_routes_worker_wakes_to_held_successor_without_inventing_liveness() {
    let dir = tempfile::tempdir().unwrap();
    let state = ReplacementState::open(dir.path().join("manager-replacements.json")).unwrap();
    let mut op = operation();
    op["transferIntent"] = true.into();
    state
        .edit(|d| {
            d.operations.push(op.clone());
            Ok(())
        })
        .unwrap();
    assert_eq!(state.worker_wake_target("old", "worker").unwrap(), "new");
    assert_eq!(state.automatic_wake_target("old").unwrap(), "old");
    assert!(state.parked_successor("new"));
    assert!(
        state
            .hold_message("new", "finished", &[("worker".into(), "sig".into())])
            .unwrap()
    );
    assert_eq!(state.signature("worker").as_deref(), Some("sig"));
    let actual=state.enrich(json!({"sessionId":"worker","status":"ended","mode":"stopped","usage":{"tokens":12},"parentSessionId":"old"}));
    assert_eq!(actual["parentSessionId"], "new");
    assert_eq!(actual["mode"], "stopped");
    assert_eq!(actual["status"], "ended");
    let remote = json!({"sessionId":"worker","hub":"peer","parentSessionId":"remote-owner"});
    assert_eq!(state.enrich(remote.clone()), remote);
}
#[test]
fn manual_owner_redirect_and_worker_metadata_beat_historical_lineage() {
    let dir = tempfile::tempdir().unwrap();
    let state = ReplacementState::open(dir.path().join("journal.json")).unwrap();
    let mut op = operation();
    op["committed"] = true.into();
    op["phase"] = "complete".into();
    state
        .edit(|d| {
            d.operations.push(op);
            Ok(())
        })
        .unwrap();
    state
        .note_manual_reparent(
            "new",
            "other",
            &["worker".into()],
            json!({"sessionId":"other","cwd":"/project","isWakeTarget":true}),
        )
        .unwrap();
    assert_eq!(state.wake_target("old").unwrap(), "other");
    assert_eq!(state.worker_wake_target("old", "worker").unwrap(), "other");
    assert_eq!(state.automatic_wake_target("old").unwrap(), "new");
}
#[test]
fn admission_guard_survives_fence_and_drops_exact_count() {
    let dir = tempfile::tempdir().unwrap();
    let state = ReplacementState::open(dir.path().join("journal.json")).unwrap();
    let guard = state.admit(&["old", "old"]).unwrap();
    assert_eq!(state.active_count("old"), 1);
    state
        .edit(|d| {
            d.operations.push(operation());
            Ok(())
        })
        .unwrap();
    assert!(state.admit(&["old"]).is_err());
    assert_eq!(state.active_count("old"), 1);
    drop(guard);
    assert_eq!(state.active_count("old"), 0);
}
#[test]
fn failed_journal_mutation_rolls_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.json");
    let state = ReplacementState::open(path.clone()).unwrap();
    state
        .edit(|d| {
            d.operations.push(operation());
            Ok(())
        })
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    assert!(
        state
            .edit(|d| {
                d.operations[0]["committed"] = "forged".into();
                Ok(())
            })
            .is_err()
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn acknowledgement_and_hold_cannot_clear_a_newer_finish() {
    let dir = tempfile::tempdir().unwrap();
    let state = ReplacementState::open(dir.path().join("journal.json")).unwrap();
    let op = operation();
    let id = op["operationId"].as_str().unwrap().to_string();
    state
        .edit(|d| {
            d.operations.push(op);
            Ok(())
        })
        .unwrap();
    state
        .record_finish("old", "worker", "first reply", false)
        .unwrap();
    state
        .record_finish("old", "worker", "newer reply", false)
        .unwrap();
    assert!(
        !state
            .record_signature_for("worker", "first-sig", Some("first reply"))
            .unwrap()
    );
    assert_eq!(
        state.get(&id).unwrap()["finishes"]["worker"]["reply"],
        "newer reply"
    );
    state
        .hold_message(
            "old",
            "first message",
            &[("worker".into(), "first-sig".into())],
        )
        .unwrap();
    assert_eq!(
        state.get(&id).unwrap()["finishes"]["worker"]["reply"],
        "newer reply"
    );
    assert!(
        state
            .record_signature_for("worker", "newer-sig", Some("newer reply"))
            .unwrap()
    );
    assert!(
        state.get(&id).unwrap()["finishes"]
            .as_object()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn finish_acknowledgement_is_fenced_by_stop_state_as_well_as_reply() {
    let dir = tempfile::tempdir().unwrap();
    let state = ReplacementState::open(dir.path().join("journal.json")).unwrap();
    let op = operation();
    let id = op["operationId"].as_str().unwrap().to_string();
    state
        .edit(|d| {
            d.operations.push(op);
            Ok(())
        })
        .unwrap();
    state
        .record_finish("old", "worker", "same reply", false)
        .unwrap();
    state
        .record_finish("old", "worker", "same reply", true)
        .unwrap();
    assert!(
        !state
            .record_signature_for_finish("worker", "earlier", "same reply", false)
            .unwrap()
    );
    assert_eq!(
        state.get(&id).unwrap()["finishes"]["worker"]["stopped"],
        true
    );
    assert!(
        state
            .record_signature_for_finish("worker", "latest", "same reply", true)
            .unwrap()
    );
}

#[test]
fn fresh_host_metadata_can_remove_a_previous_manager_role() {
    let dir = tempfile::tempdir().unwrap();
    let state = ReplacementState::open(dir.path().join("journal.json")).unwrap();
    state.remember_child(json!({"sessionId":"manager","cwd":"/project","isWakeTarget":true,"dispatchAdmission":{"prompt":"must not be copied"}})).unwrap();
    state.remember_child(json!({"sessionId":"manager","cwd":"/project","isWakeTarget":false,"parentSessionId":"ordinary"})).unwrap();
    let metadata = state.metadata("manager").unwrap();
    assert_eq!(metadata["isWakeTarget"], false);
    assert_eq!(metadata["parentSessionId"], "ordinary");
    assert!(metadata.get("dispatchAdmission").is_none());
}

#[test]
fn manual_transfer_exclusively_fences_both_owners_and_releases_on_drop() {
    let dir = tempfile::tempdir().unwrap();
    let state = ReplacementState::open(dir.path().join("journal.json")).unwrap();
    let launch = state.admit(&["old"]).unwrap();
    assert!(state.manual_admission(&["old", "new"]).is_err());
    drop(launch);
    let transfer = state.manual_admission(&["old", "new"]).unwrap();
    assert!(state.admit(&["old"]).is_err());
    assert!(state.admit(&["new"]).is_err());
    assert!(state.manual_admission(&["new"]).is_err());
    assert!(state.admit(&["unrelated"]).is_ok());
    drop(transfer);
    assert!(state.admit(&["old", "new"]).is_ok());
}

// Settlement of handoffs an earlier build left open. No bus method can bind,
// cancel or resolve one any more, so startup must leave no manager fenced.
struct Settle {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
    state: Arc<ReplacementState>,
    tasks: Arc<TaskStore>,
}
fn settle_fixture(op: Value) -> (Settle, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.json");
    let state = ReplacementState::open(path.clone()).unwrap();
    let tasks = Arc::new(TaskStore::open(dir.path().join("history.json")).unwrap());
    tasks.transaction(|h|{h.tasks.push(json!({"taskId":"task","ownerSessionId":"old","ownerLabel":"Old","projectCwd":"/project","title":"Work","createdAt":"2026-09-28T00:00:00Z","attempts":[]}));Ok(())}).unwrap();
    let id = op["operationId"].as_str().unwrap().to_string();
    state
        .edit(|d| {
            d.operations.push(op);
            Ok(())
        })
        .unwrap();
    (
        Settle {
            _dir: dir,
            path,
            state,
            tasks,
        },
        id,
    )
}
fn owner(f: &Settle) -> Value {
    f.tasks.task("task").unwrap().unwrap()["ownerSessionId"].clone()
}
#[test]
fn an_uncommitted_handoff_is_cancelled_and_the_source_keeps_its_fleet() {
    let mut op = operation();
    op["phase"] = "recovery-required".into();
    op["deliveries"] = json!([
        {"id":"prep","kind":"preparation","text":"checkpoint","status":"sending"},
        {"id":"held","kind":"message","text":"later","status":"pending"}
    ]);
    let (f, id) = settle_fixture(op);
    assert!(f.state.assert_available("old").is_err());
    f.state.settle_abandoned(&f.tasks).unwrap();
    let settled = f.state.get(&id).unwrap();
    assert_eq!(settled["phase"], "cancelled");
    assert_eq!(settled["transferIntent"], false);
    assert_eq!(settled["deliveries"][0]["status"], "uncertain");
    assert_eq!(
        settled["deliveries"][1]["status"], "pending",
        "a held message is retained, never replayed"
    );
    assert!(f.state.assert_available("old").is_ok());
    assert!(f.state.assert_resume("old").is_ok());
    assert_eq!(f.state.wake_target("old").unwrap(), "old");
    assert_eq!(owner(&f), "old");
}
#[test]
fn a_committed_handoff_completes_on_the_successor_without_replaying_the_kickoff() {
    let mut op = operation();
    op["phase"] = "activating".into();
    op["committed"] = true.into();
    op["bound"] = true.into();
    op["deliveries"] = json!([{"id":"kickoff","kind":"kickoff","text":"go","status":"sending"}]);
    let (f, id) = settle_fixture(op);
    // An older build restarting mid-activation left both managers fenced.
    assert!(f.state.assert_resume("new").is_err());
    f.state.settle_abandoned(&f.tasks).unwrap();
    let settled = f.state.get(&id).unwrap();
    assert_eq!(settled["phase"], "complete");
    assert_eq!(settled["deliveries"][0]["status"], "uncertain");
    assert!(f.state.assert_available("new").is_ok());
    assert!(f.state.assert_resume("new").is_ok());
    assert!(
        f.state.assert_resume("old").is_err(),
        "the predecessor stays retired"
    );
    assert_eq!(f.state.wake_target("old").unwrap(), "new");
    assert_eq!(f.state.worker_wake_target("old", "worker").unwrap(), "new");
}
#[test]
fn an_interrupted_task_transfer_rolls_forward_to_the_successor() {
    let mut op = operation();
    op["phase"] = "transferring".into();
    op["transferIntent"] = true.into();
    let (f, id) = settle_fixture(op);
    f.state.settle_abandoned(&f.tasks).unwrap();
    let settled = f.state.get(&id).unwrap();
    assert_eq!(settled["phase"], "complete");
    assert_eq!(settled["committed"], true);
    assert_eq!(owner(&f), "new");
    assert!(f.state.assert_available("new").is_ok());
    assert_eq!(f.state.wake_target("old").unwrap(), "new");
}
#[test]
fn a_refused_task_transfer_stays_fenced_and_settles_once_it_can() {
    let mut op = operation();
    op["phase"] = "transferring".into();
    op["transferIntent"] = true.into();
    let (f, id) = settle_fixture(op);
    f.tasks
        .transaction(|h| {
            h.tasks[0]["dispatchReservation"] = json!({"token":"pending"});
            Ok(())
        })
        .unwrap();
    f.state.settle_abandoned(&f.tasks).unwrap();
    let fenced = f.state.get(&id).unwrap();
    assert_eq!(fenced["phase"], "recovery-required");
    assert!(
        fenced["error"]
            .as_str()
            .unwrap()
            .contains("Task transfer refused")
    );
    assert!(f.state.assert_available("old").is_err());
    assert_eq!(owner(&f), "old");
    f.tasks
        .transaction(|h| {
            h.tasks[0]
                .as_object_mut()
                .unwrap()
                .remove("dispatchReservation");
            Ok(())
        })
        .unwrap();
    f.state.settle_abandoned(&f.tasks).unwrap();
    assert_eq!(f.state.get(&id).unwrap()["phase"], "complete");
    assert_eq!(owner(&f), "new");
}
#[test]
fn settlement_is_durable_and_leaves_finished_handoffs_alone() {
    let mut open = operation();
    open["phase"] = "binding".into();
    open["committed"] = true.into();
    let mut done = operation();
    done["sourceSessionId"] = "earlier".into();
    done["successorSessionId"] = "old".into();
    done["phase"] = "failed".into();
    done["error"] = "kept".into();
    let done_id = done["operationId"].as_str().unwrap().to_string();
    let (f, id) = settle_fixture(open);
    f.state
        .edit(|d| {
            d.operations.push(done.clone());
            Ok(())
        })
        .unwrap();
    f.state.settle_abandoned(&f.tasks).unwrap();
    let bytes = std::fs::read(&f.path).unwrap();
    let reopened = ReplacementState::open(f.path.clone()).unwrap();
    assert_eq!(reopened.get(&id).unwrap()["phase"], "complete");
    assert_eq!(reopened.get(&done_id).unwrap()["error"], "kept");
    reopened.settle_abandoned(&f.tasks).unwrap();
    assert_eq!(
        std::fs::read(&f.path).unwrap(),
        bytes,
        "a second start changes nothing"
    );
}

#[test]
fn a_deleted_managers_launch_is_dropped_but_not_the_handoff_it_took_part_in() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.json");
    let state = ReplacementState::open(path.clone()).unwrap();
    let launch = |label: &str| json!({"options":{"manager":true,"cwd":"/project","label":label}});
    state.remember_launch("deleted", launch("Secret")).unwrap();
    state.remember_launch("kept", launch("Kept")).unwrap();
    state
        .edit(|d| {
            d.operations.push(operation());
            Ok(())
        })
        .unwrap();
    assert!(state.forget("deleted").unwrap());
    assert!(!state.forget("deleted").unwrap());
    assert!(!state.forget("old").unwrap());
    let state = ReplacementState::open(path).unwrap();
    assert!(state.metadata("deleted").is_none());
    assert_eq!(state.metadata("kept").unwrap()["label"], "Kept");
    assert_eq!(state.records().len(), 1);
}
