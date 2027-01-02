use super::*;

/// Whose task is not done yet stays, and so does who works on it.
#[test]
fn unfinished_tasks_name_their_manager_and_their_workers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dispatch-history.json");
    let store = TaskStore::open(path.clone()).unwrap();
    let task = |id: &str, more: Value| {
        let mut task = json!({"taskId":id,"ownerSessionId":format!("{id}-owner"),"projectCwd":"/p",
            "attempts":[{"dispatchId":"d","sessionId":format!("{id}-worker"),"metrics":{}}]});
        for (key, value) in more.as_object().unwrap() {
            task[key] = value.clone();
        }
        task
    };
    let steps = |state: &str| json!({"workflow":{"steps":[{"id":"a","state":"completed"},{"id":"b","state":state,"sessionId":""}]}});
    let mut cancelled = steps("waiting");
    cancelled["cancelled"] = true.into();
    let request = |id: &str, delivery: &str| {
        json!({"requestId":id,"ownerSessionId":format!("{id}-owner"),"sourceSessionId":"s","revision":1,
            "delivery":delivery,"sourceCwd":"/p","createdAt":"now","digest":"0".repeat(64),"attempts":[]})
    };
    let history = json!({"version":1,"tasks":[
        task("open", steps("waiting")),
        task("reserved", json!({"dispatchReservation":{"token":"t"}})),
        task("plain", json!({})),
        task("done", steps("completed")),
        task("failed", steps("failed")),
        task("cancelled", cancelled),
    ],"requests":[request("asked", "pending"), request("refused", "rejected")]});
    std::fs::write(&path, history.to_string()).unwrap();
    let named = [
        "asked-owner",
        "open-owner",
        "open-worker",
        "reserved-owner",
        "reserved-worker",
    ];
    assert_eq!(store.unfinished().unwrap(), named.map(str::to_owned).into());
    std::fs::write(&path, "{").unwrap();
    assert!(store.unfinished().is_err());
}
