//! Bytes written by the retired Electron app's TypeScript stores, which the Rust
//! stores still import from those installs; not Rust-produced seed data and not
//! a claim about every historical version or unknown root-envelope field.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use workspacer_hub::services::{
    fleet::manager_replacements::ReplacementState,
    fleet::task_store::{TaskStore, revision},
};
fn capture(name: &str) -> (Vec<u8>, Value) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let directory = root.join("services/hub-rs/assets/persisted-ts");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(directory.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["origin"], "current-retained-typescript-writers");
    assert_eq!(manifest["artifacts"].as_object().unwrap().len(), 3);
    assert_eq!(manifest["sources"].as_object().unwrap().len(), 6);
    for (source, expected) in manifest["sources"].as_object().unwrap() {
        let expected = expected.as_str().unwrap();
        assert!(expected.len() == 64 && expected.bytes().all(|c| c.is_ascii_hexdigit()));
        // The writers and the capture script were deleted with the Electron
        // app; the recorded hashes stay as provenance. A source that comes back
        // must still be the captured one.
        if let Ok(bytes) = std::fs::read(root.join(source)) {
            assert_eq!(
                format!("{:x}", Sha256::digest(bytes)),
                expected,
                "writer source drift: {source}"
            );
        }
    }
    let bytes = std::fs::read(directory.join(name)).unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(&bytes)),
        manifest["artifacts"][name].as_str().unwrap(),
        "raw TS writer bytes drifted"
    );
    let value = serde_json::from_slice(&bytes).unwrap();
    (bytes, value)
}
#[test]
fn typescript_task_history_import_keeps_ids_metrics_and_owner_cas_across_rewrite() {
    let (bytes, original) = capture("dispatch-history.json");
    assert!(original.get("requests").is_none());
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("dispatch-history.json");
    std::fs::write(&file, &bytes).unwrap();
    let store = TaskStore::open(file.clone()).unwrap();
    let tasks = store.list().unwrap();
    assert_eq!(tasks.len(), 2);
    let id = original["tasks"][0]["taskId"].as_str().unwrap();
    let imported = store.task(id).unwrap().unwrap();
    assert_eq!(imported["attempts"][0]["sessionId"], "completed-worker");
    assert_eq!(imported["attempts"][0]["metrics"]["inputTokens"], 123);
    assert_eq!(imported["attempts"][0]["resultContract"], "valid");
    for task in &tasks {
        assert_eq!(task["attempts"][0]["live"], false);
        assert_eq!(task["attempts"][0]["stale"], true);
    }
    assert_eq!(
        std::fs::read(&file).unwrap(),
        bytes,
        "read/import must not rewrite history"
    );
    assert!(
        store
            .mutate_owned(
                id,
                "foreign",
                "/writer-project",
                revision(&imported),
                || Ok(()),
                |_| Ok(())
            )
            .is_err()
    );
    assert_eq!(
        std::fs::read(&file).unwrap(),
        bytes,
        "refusal must preserve bytes"
    );
    store
        .mutate_owned(
            id,
            "manager",
            "/writer-project",
            revision(&imported),
            || Ok(()),
            |task| {
                task["title"] = json!("reviewed title");
                Ok(())
            },
        )
        .unwrap();
    drop(store);
    let reopened = TaskStore::open(file).unwrap();
    let raw = reopened.snapshot().unwrap();
    assert_eq!(
        raw.tasks[0]["attempts"], original["tasks"][0]["attempts"],
        "nested retained execution evidence must survive an unrelated title edit"
    );
    assert_eq!(raw.tasks[1], original["tasks"][1]);
    assert_eq!(raw.tasks[0]["taskId"], id);
    assert_eq!(raw.tasks[0]["title"], "reviewed title");
    assert!(reopened.requests("foreign").unwrap().is_empty());
}
#[test]
fn typescript_replacement_import_settles_without_replay() {
    let (bytes, original) = capture("manager-replacements.json");
    assert!(original.get("pendingSignatures").is_none());
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("manager-replacements.json");
    std::fs::write(&file, &bytes).unwrap();
    let id = original["operations"][0]["operationId"].as_str().unwrap();
    let state = ReplacementState::open(file.clone()).unwrap();
    assert_eq!(state.get(id).unwrap(), original["operations"][0]);
    assert_eq!(
        std::fs::read(&file).unwrap(),
        bytes,
        "opening alone must not rewrite"
    );
    // The capture is a committed handoff caught mid-activation. Only the
    // dropped desktop board could finish it, so startup settles it on the
    // successor; the in-flight kickoff becomes uncertain and is not replayed.
    let tasks = TaskStore::open(dir.path().join("dispatch-history.json")).unwrap();
    state.settle_abandoned(&tasks).unwrap();
    let settled = state.get(id).unwrap();
    assert_eq!(settled["phase"], "complete");
    assert_eq!(settled["deliveries"][0]["status"], "uncertain");
    assert_eq!(settled["launch"], original["operations"][0]["launch"]);
    assert_eq!(settled["metadata"], original["operations"][0]["metadata"]);
    assert_eq!(settled["finishes"], original["operations"][0]["finishes"]);
    assert!(state.assert_resume("old").is_err());
    assert!(state.assert_resume("new").is_ok());
    assert_eq!(state.wake_target("old").unwrap(), "new");
    assert_eq!(
        state.metadata("queued-child").unwrap(),
        original["pendingMetadata"]["queued-child"]
    );
    drop(state);
    let again = ReplacementState::open(file).unwrap();
    again.settle_abandoned(&tasks).unwrap();
    let repeat = again.get(id).unwrap();
    assert_eq!(repeat, settled);
}
