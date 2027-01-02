use serde_json::Value;
use workspacer_hub::services::fleet::fleet_messages;
#[test]
fn shared_fleet_message_contracts() {
    let corpus: Value =
        serde_json::from_str(include_str!("../../../contracts/fleet-message-cases.json")).unwrap();
    assert!(corpus["cases"].as_array().unwrap().len() >= 18);
    for case in corpus["cases"].as_array().unwrap() {
        assert_eq!(
            fleet_messages::build(
                case["kind"].as_str().unwrap(),
                case["entries"].as_array().unwrap(),
                case["audience"] == "ordinary-parent"
            )
            .unwrap(),
            case["expected"].as_str().unwrap(),
            "{}",
            case["name"]
        );
    }
    assert!(corpus["excerpts"].as_array().unwrap().len() >= 3);
    for case in corpus["excerpts"].as_array().unwrap() {
        assert_eq!(
            fleet_messages::excerpt(case["input"].as_str().unwrap()),
            case["expected"].as_str().unwrap()
        );
    }
}

#[test]
fn labelled_and_unlabelled_sender_headers_match_retained_wire_text() {
    assert_eq!(
        fleet_messages::sender_header("worker1", "Rust Worker"),
        "[fleet] session:worker1 (Rust Worker) says:\n"
    );
    assert_eq!(
        fleet_messages::sender_header("worker2", ""),
        "[fleet] session:worker2 says:\n"
    );
}

#[test]
fn workflow_instructions_follow_full_result_and_are_manager_only() {
    let entries = [
        serde_json::json!({"sessionId":"worker","label":"Worker","cwd":"/project",
        "fullReply":"complete reply","workflowInstructions":"NEXT PINNED STEP"}),
    ];
    let manager = fleet_messages::build("worker-finished", &entries, false).unwrap();
    assert!(manager.find("complete reply").unwrap() < manager.find("NEXT PINNED STEP").unwrap());
    let ordinary = fleet_messages::build("worker-finished", &entries, true).unwrap();
    assert!(ordinary.contains("complete reply"));
    assert!(!ordinary.contains("NEXT PINNED STEP"));
}

/// Search leaves these out, but for what the user wrote after one. A kind, or a
/// tail with a new ending, has to be known to `is_generated`.
#[test]
fn every_fleet_message_is_told_from_the_users_words() {
    use workspacer_kernel::user_request::is_generated;
    let assets: Value =
        serde_json::from_str(include_str!("../assets/fleet-messages.json")).unwrap();
    let row = serde_json::json!({"sessionId":"w","label":"W","cwd":"/p","fullReply":"done\n\nall of it",
        "workflowInstructions":"Next: step two."});
    let mut rows = vec![row.clone()];
    for (key, value) in [("failed", "credit balance is too low"), ("ended", "killed")] {
        let mut row = row.clone();
        row[key] = value.into();
        rows.push(row);
    }
    for kind in assets["headers"].as_object().unwrap().keys() {
        for row in &rows {
            for ordinary in [false, true] {
                let text =
                    fleet_messages::build(kind, std::slice::from_ref(row), ordinary).unwrap();
                assert!(is_generated(&text), "{text}");
                let asked = format!("{text}\nwhat did it do?");
                assert!(!is_generated(&asked), "{asked}");
            }
        }
    }
}
