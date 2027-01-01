use super::*;
use crate::services::workspace::tickets::proposals::Proposals;
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Mutex};

/// The exact text every client parses, from the shared contract.
#[test]
fn shared_link_update_contract() {
    let corpus: Value = serde_json::from_str(include_str!(
        "../../../../../../contracts/link-update-message-cases.json"
    ))
    .unwrap();
    let cases = corpus["decisions"].as_array().unwrap();
    assert!(cases.len() >= 5);
    for case in cases {
        let proposals: Vec<Proposal> = serde_json::from_value(case["proposals"].clone()).unwrap();
        let (text, count) = message(&proposals);
        assert_eq!(text, case["expected"].as_str().unwrap(), "{}", case["name"]);
        assert_eq!(count, proposals.len());
        assert!(!workspacer_kernel::user_request::is_user_request(&text));
        assert!(workspacer_kernel::user_request::is_generated(&text));
    }
}

fn rejected(id: &str, session: &str, key: &str, why: &str) -> Value {
    json!({"id": id, "revision": "r", "session": {"id": session}, "reason": "why",
        "write": {"op": "comment", "key": key, "body": "hi"},
        "shown": {"title": "Login", "url": format!("https://acme.test/browse/{key}")},
        "state": "rejected", "rejection": why, "created": now(), "updated": now()})
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn store(rows: Value) -> (tempfile::TempDir, Arc<Proposals>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ticket-proposals.json");
    std::fs::write(&path, rows.to_string()).unwrap();
    (dir, Proposals::for_tests(path))
}

#[derive(Default)]
struct Desk {
    away: Mutex<BTreeSet<String>>,
    busy: Mutex<BTreeSet<String>>,
    outcome: Mutex<Option<fn() -> MessageOutcome>>,
    sent: Mutex<Vec<(String, String)>>,
}

impl Desk {
    fn sent(&self) -> Vec<(String, String)> {
        std::mem::take(&mut self.sent.lock().unwrap())
    }
}

impl Host for Desk {
    fn live(&self) -> Vec<String> {
        let away = self.away.lock().unwrap();
        ["a", "b"]
            .iter()
            .filter(|id| !away.contains(**id))
            .map(|id| (*id).to_owned())
            .collect()
    }
    fn idle(&self, session: &str) -> bool {
        !self.busy.lock().unwrap().contains(session)
    }
    async fn tell(&self, session: &str, text: &str) -> MessageOutcome {
        let row = (session.to_owned(), text.to_owned());
        self.sent.lock().unwrap().push(row);
        match *self.outcome.lock().unwrap() {
            Some(outcome) => outcome(),
            None => MessageOutcome::Delivered(json!({"ok": true})),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_decision_waits_for_its_session_and_is_told_once() {
    let (dir, proposals) = store(json!([
        rejected("one", "a", "PROJ-7", "Not now"),
        rejected("two", "a", "PROJ-8", "Never"),
        rejected("three", "a", "PROJ-7", "Nor this"),
        rejected("four", "b", "PROJ-9", ""),
    ]));
    let desk = Desk::default();
    let mut told = Told::default();
    desk.busy.lock().unwrap().insert("a".into());
    desk.away.lock().unwrap().insert("b".into());
    pass(&mut told, &desk, &proposals).await;
    assert!(desk.sent().is_empty(), "one is busy, the other not running");

    // Free again: one message about its ticket, then the next ticket.
    desk.busy.lock().unwrap().clear();
    pass(&mut told, &desk, &proposals).await;
    let sent = desk.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "a");
    assert!(sent[0].1.contains("PROJ-7") && sent[0].1.contains("(2 new)"));
    assert!(sent[0].1.contains("  > Not now\n") && sent[0].1.contains("  > Nor this\n"));
    assert!(!sent[0].1.contains("PROJ-8"));
    pass(&mut told, &desk, &proposals).await;
    assert!(desk.sent().is_empty(), "its row may not say busy yet");
    tokio::time::advance(GAP).await;
    pass(&mut told, &desk, &proposals).await;
    assert!(desk.sent()[0].1.contains("PROJ-8"));
    tokio::time::advance(GAP).await;
    pass(&mut told, &desk, &proposals).await;
    assert!(desk.sent().is_empty(), "each is told once");

    // Also after a restart, and the session that was not running is told
    // when it is back.
    let again = Proposals::for_tests(dir.path().join("ticket-proposals.json"));
    desk.away.lock().unwrap().clear();
    pass(&mut Told::default(), &desk, &again).await;
    let sent = desk.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "b");
}

#[tokio::test(start_paused = true)]
async fn what_did_not_arrive_is_sent_again_and_what_may_have_waits() {
    let (_dir, proposals) = store(json!([rejected("one", "a", "PROJ-7", "No")]));
    let desk = Desk::default();
    let mut told = Told::default();
    *desk.outcome.lock().unwrap() = Some(|| MessageOutcome::Rejected(anyhow::anyhow!("busy")));
    pass(&mut told, &desk, &proposals).await;
    assert_eq!(desk.sent().len(), 1);
    tokio::time::advance(GAP).await;
    *desk.outcome.lock().unwrap() = Some(|| MessageOutcome::Uncertain(anyhow::anyhow!("lost")));
    pass(&mut told, &desk, &proposals).await;
    assert_eq!(desk.sent().len(), 1);
    tokio::time::advance(GAP * 2).await;
    pass(&mut told, &desk, &proposals).await;
    assert!(desk.sent().is_empty(), "it may have arrived");
    tokio::time::advance(UNSURE_GAP).await;
    *desk.outcome.lock().unwrap() = None;
    pass(&mut told, &desk, &proposals).await;
    assert_eq!(desk.sent().len(), 1, "but it is never dropped");
    tokio::time::advance(UNSURE_GAP).await;
    pass(&mut told, &desk, &proposals).await;
    assert!(desk.sent().is_empty());
}

#[test]
fn a_long_version_is_cut_and_says_so() {
    let mut row = rejected("one", "a", "PROJ-7", "");
    row["state"] = json!("applied");
    row["edited"] = json!(true);
    row["write"]["body"] = json!("é".repeat(9_000));
    let one: Proposal = serde_json::from_value(row).unwrap();
    let (text, count) = message(&[one.clone(), one]);
    assert_eq!(count, 1, "the second goes in a message of its own");
    assert!(text.contains("(1 new)") && text.contains("\n  … (more"));
    assert!(text.len() < MESSAGE_LIMIT + 1_000);
}
