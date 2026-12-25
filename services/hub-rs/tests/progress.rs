use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use workspacer_hub::services::fleet::progress::{
    Deliver, Progress, UncertainDelivery, flatten_note,
};

/// The service, the (target, text) deliveries, and the session rows it reads.
type Fixture = (
    Progress,
    Arc<Mutex<Vec<(String, String)>>>,
    Arc<Mutex<Vec<Value>>>,
);
fn fixture(fail: bool) -> Fixture {
    if fail {
        fixture_with(|| anyhow::anyhow!("delivery unavailable"))
    } else {
        fixture_of(None)
    }
}
fn fixture_with(error: fn() -> anyhow::Error) -> Fixture {
    fixture_of(Some(error))
}
fn fixture_of(error: Option<fn() -> anyhow::Error>) -> Fixture {
    let rows = Arc::new(Mutex::new(vec![
        json!({"sessionId":"worker","parentSessionId":"parent","cwd":"/project/leaf"}),
        json!({"sessionId":"parent","status":"idle"}),
    ]));
    let lookup = rows.clone();
    let deliveries = Arc::new(Mutex::new(Vec::new()));
    let sent = deliveries.clone();
    let deliver: Deliver = Arc::new(move |id, text| {
        let sent = sent.clone();
        Box::pin(async move {
            sent.lock().unwrap().push((id, text));
            error.map_or(Ok(()), |error| Err(error()))
        })
    });
    (
        Progress::new(
            Arc::new(move |id| {
                lookup
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|row| row["sessionId"] == id)
                    .cloned()
            }),
            deliver,
        ),
        deliveries,
        rows,
    )
}
#[tokio::test]
async fn progress_only_reaches_current_parent_and_never_claims_completion() {
    let (reports, sent, rows) = fixture(false);
    let response=reports.report(json!({"callerSessionId":"worker","note":"\nphase\tlanded\u{feff}now ","needsDecision":true}),0).await.unwrap();
    assert_eq!(response, json!({"deliveredTo":"parent"}));
    let message = sent.lock().unwrap()[0].1.clone();
    assert!(message.starts_with(
        "[fleet] Progress update from a worker — it is STILL RUNNING; this is NOT a completion:"
    ));
    assert!(message.contains(
        "leaf (session:worker, cwd /project/leaf) — NEEDS A DECISION — reports: phase landed now"
    ));
    rows.lock().unwrap()[1]["status"] = "ended".into();
    assert!(
        reports
            .report(json!({"callerSessionId":"worker","note":"second"}), 60000)
            .await
            .unwrap_err()
            .to_string()
            .contains("has ended")
    );
    assert_eq!(sent.lock().unwrap().len(), 1);
}
#[tokio::test]
async fn an_undelivered_report_can_be_sent_again_and_repeats_still_refuse_out_loud() {
    let rejected = || anyhow::anyhow!("delivery unavailable");
    let (reports, sent, _) = fixture_with(rejected);
    let report = |note: &'static str, at| {
        reports.report(json!({"callerSessionId":"worker","note":note}), at)
    };
    for at in 0..25 {
        // More than the 20 a session may send: none of these arrived.
        let error = report("first", at).await.unwrap_err().to_string();
        assert!(error.contains("delivery unavailable"), "{error}");
    }
    assert_eq!(sent.lock().unwrap().len(), 25);

    let (reports, sent, _) = fixture(false);
    let report = |note: &'static str, at| {
        reports.report(json!({"callerSessionId":"worker","note":note}), at)
    };
    report("first", 0).await.unwrap();
    let same = report("first", 60_000).await.unwrap_err().to_string();
    assert!(same.contains("same note"), "{same}");
    let soon = report("second", 1000).await.unwrap_err().to_string();
    assert!(soon.contains("one per 60s"), "{soon}");
    assert_eq!(sent.lock().unwrap().len(), 1);
}
#[tokio::test]
async fn a_report_that_may_have_arrived_stays_charged() {
    let (reports, sent, _) = fixture_with(|| UncertainDelivery("timed out".into()).into());
    let report = |at| reports.report(json!({"callerSessionId":"worker","note":"first"}), at);
    let error = report(0).await.unwrap_err().to_string();
    assert!(error.contains("do not retry automatically"), "{error}");
    let same = report(60_000).await.unwrap_err().to_string();
    assert!(same.contains("same note"), "{same}");
    assert_eq!(sent.lock().unwrap().len(), 1);
}
#[tokio::test]
async fn total_report_and_utf16_note_caps_are_explicit() {
    let (reports, sent, _) = fixture(false);
    assert!(
        reports
            .report(
                json!({"callerSessionId":"worker","note":"😀".repeat(251)}),
                0
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("502 characters")
    );
    for n in 0..20 {
        reports
            .report(
                json!({"callerSessionId":"worker","note":format!("phase {n}")}),
                n * 60000,
            )
            .await
            .unwrap();
    }
    assert!(
        reports
            .report(
                json!({"callerSessionId":"worker","note":"one more"}),
                20 * 60000
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("20 progress updates")
    );
    assert_eq!(sent.lock().unwrap().len(), 20);
    assert_eq!(flatten_note("a\u{0085}b"), "a\u{0085}b");
}

#[tokio::test]
async fn malformed_decision_flags_refuse_before_delivery_or_budget_use_on_the_bus() {
    use workspacer_hub::{Hub, Options, client::Client};
    for bad in [json!("true"), json!(1), json!([]), json!({})] {
        let (reports, sent, _) = fixture(false);
        let reports = Arc::new(reports);
        let hub = Hub::start(Options::default().handler(
            "fleet.reportProgress",
            move |_, params| {
                let reports = reports.clone();
                async move { reports.report(params, 0).await }
            },
        ))
        .unwrap();
        hub.ready().await.unwrap();
        let client = Client::connect(&hub.handle()).await.unwrap();
        let refused = client
            .call(
                "fleet.reportProgress",
                json!({"callerSessionId":"worker","note":"same note","needsDecision":bad}),
            )
            .await;
        let accepted = client
            .call(
                "fleet.reportProgress",
                json!({"callerSessionId":"worker","note":"same note","needsDecision":null}),
            )
            .await;
        client.close();
        tokio::task::spawn_blocking(move || hub.shutdown())
            .await
            .unwrap()
            .unwrap();
        assert!(refused.is_err(), "accepted malformed decision flag {bad}");
        assert_eq!(accepted.unwrap(), json!({"deliveredTo":"parent"}));
        assert_eq!(sent.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn identity_note_and_parent_refusals_have_no_delivery_or_budget_effect() {
    let (reports, sent, rows) = fixture(false);
    rows.lock().unwrap().extend([
        json!({"sessionId":"lonely"}),
        json!({"sessionId":"dead-parent","status":"ended"}),
        json!({"sessionId":"orphan","parentSessionId":"dead-parent"}),
    ]);
    for (params, reason) in [
        (json!({"note":"hi"}), "could not identify"),
        (
            json!({"callerSessionId":"worker","note":"   "}),
            "non-empty note",
        ),
        (
            json!({"callerSessionId":"missing","note":"hi"}),
            "not a tracked session",
        ),
        (
            json!({"callerSessionId":"lonely","note":"hi"}),
            "no parent session",
        ),
        (json!({"callerSessionId":"orphan","note":"hi"}), "has ended"),
        (
            json!({"callerSessionId":"worker","note":"x".repeat(501)}),
            "limit is 500",
        ),
    ] {
        let error = reports.report(params, 0).await.unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
    }
    assert!(sent.lock().unwrap().is_empty());
    assert_eq!(
        reports
            .report(json!({"callerSessionId":"worker","note":"hi"}), 0)
            .await
            .unwrap(),
        json!({"deliveredTo":"parent"})
    );
    assert_eq!(sent.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_parent_paused_for_idleness_still_hears_progress() {
    let (reports, sent, rows) = fixture(false);
    // A message resumes such a parent; one that was closed gets none.
    rows.lock().unwrap()[1] =
        json!({"sessionId":"parent","status":"ended","mode":"stopped","stop_reason":"idle"});
    reports
        .report(json!({"callerSessionId":"worker","note":"landed"}), 0)
        .await
        .unwrap();
    assert_eq!(sent.lock().unwrap().len(), 1);
}
