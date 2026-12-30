use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
#[derive(Default)]
struct Fake {
    sent: Mutex<Vec<(String, Value)>>,
    statuses: Mutex<BTreeMap<String, u16>>,
}
impl Sender for Fake {
    fn send<'a>(
        &'a self,
        _: &'a crypto::Keys,
        sub: &'a Subscription,
        payload: Vec<u8>,
        _: &'a crypto::Delivery<'a>,
    ) -> Attempt<'a> {
        Box::pin(async move {
            self.sent.lock().unwrap().push((
                sub.endpoint.clone(),
                serde_json::from_slice(&payload).unwrap(),
            ));
            Ok(Reply {
                status: *self
                    .statuses
                    .lock()
                    .unwrap()
                    .get(&sub.endpoint)
                    .unwrap_or(&201),
                retry_after: None,
            })
        })
    }
}
pub(super) fn quick() -> Policy {
    Policy {
        waits: vec![Duration::from_millis(10); 3],
        timeout: Duration::from_millis(500),
        max_retry_after: Duration::from_secs(120),
    }
}
pub(super) fn row(endpoint: &str) -> Value {
    let keys = crypto::Keys::generate();
    json!({"endpoint":endpoint,"keys":{"p256dh":keys.public_key,"auth":URL_SAFE_NO_PAD.encode([7u8;16])}})
}
pub(super) fn caller() -> Caller {
    Caller {
        call_id: 0,
        activity_seq: 0,
        connection_id: 1,
        authenticated_host: false,
        federated: false,
        trusted: false,
        scope: "triage".into(),
        plugin_id: String::new(),
        token_id: "device-fingerprint".into(),
        relay_scope: None,
        shows_browsers: false,
        decider: None,
        hub_service: false,
    }
}
fn event(kind: Kind) -> Notification {
    Notification {
        kind,
        title: "repo".into(),
        body: "safe body".into(),
        detail: "private words".into(),
        session: "worker".into(),
        ran_for: 70_000,
        at: 1,
        request: String::new(),
        generation: 0,
    }
}
#[test]
fn endpoints_reject_every_private_literal_family() {
    for endpoint in [
        "http://push.example/sub",
        "file:///tmp/private",
        "https://127.0.0.1/sub",
        "https://10.1.1.1/sub",
        "https://169.254.169.254/latest",
        "https://[::1]/sub",
        "https://[::ffff:127.0.0.1]/sub",
        "https://[::127.0.0.1]/sub",
        "https://[fd00::1]/sub",
        "https://[fe80::1]/sub",
        "https://224.0.0.1/sub",
        "https://user:secret@push.example/sub",
    ] {
        assert!(crypto::endpoint(endpoint).is_err(), "{endpoint}");
    }
    for endpoint in [
        "https://web.push.apple.com/sub",
        "https://updates.push.services.mozilla.com/sub",
        "https://8.8.8.8/sub",
        "https://[2606:4700:4700::1111]/sub",
    ] {
        assert!(crypto::endpoint(endpoint).is_ok(), "{endpoint}");
    }
}
fn claims(request: &axum::http::Request<Vec<u8>>) -> Value {
    let authorization = request.headers()["authorization"].to_str().unwrap();
    let jwt = authorization
        .strip_prefix("vapid t=")
        .unwrap()
        .split(',')
        .next()
        .unwrap();
    serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(jwt.split('.').nth(1).unwrap())
            .unwrap(),
    )
    .unwrap()
}
#[test]
fn encrypted_request_roundtrips_and_vapid_claims_are_audience_expiry_and_subject_only() {
    let keys = crypto::Keys::generate();
    keys.validate().unwrap();
    let user = web_push_native::p256::SecretKey::random(&mut rand::rngs::OsRng);
    use web_push_native::p256::elliptic_curve::sec1::ToEncodedPoint;
    let subscription:Subscription=serde_json::from_value(json!({"endpoint":"https://push.example:8443/opaque","keys":{"p256dh":URL_SAFE_NO_PAD.encode(user.public_key().to_encoded_point(false).as_bytes()),"auth":URL_SAFE_NO_PAD.encode([7u8;16])}})).unwrap();
    let options = crypto::Delivery {
        ttl: delivery::ttl(Kind::Needs),
        urgency: delivery::urgency(Kind::Needs),
        topic: None,
    };
    let request = crypto::request(
        &keys,
        &subscription,
        b"notification fixture".to_vec(),
        &options,
    )
    .unwrap();
    assert_eq!(request.headers()["ttl"], "21600");
    assert_eq!(request.headers()["urgency"], "high");
    assert!(request.headers().get("topic").is_none());
    assert_eq!(request.headers()["content-encoding"], "aes128gcm");
    let (_, auth) = crypto::subscription_keys(&subscription.keys).unwrap();
    let plain = web_push_native::decrypt(request.body().clone(), &user, &auth).unwrap();
    assert_eq!(plain, b"notification fixture");
    let claims = claims(&request);
    assert_eq!(claims["aud"], "https://push.example:8443");
    assert_eq!(claims["sub"], "https://github.com/DJTouchette/workspacer");
    assert!(claims.get("iat").is_none(), "{claims}");
    assert!(claims.get("nbf").is_none(), "{claims}");
    let exp = claims["exp"].as_i64().unwrap();
    let now = chrono::Utc::now().timestamp();
    assert!((exp - now - 12 * 3600).abs() < 60, "exp {exp} now {now}");
    let topic = delivery::topic(Kind::Finished, "worker").unwrap();
    let request = crypto::request(
        &keys,
        &subscription,
        b"x".to_vec(),
        &crypto::Delivery {
            ttl: delivery::ttl(Kind::Checkpoint),
            urgency: delivery::urgency(Kind::Checkpoint),
            topic: Some(&topic),
        },
    )
    .unwrap();
    assert_eq!(request.headers()["ttl"], "900");
    assert_eq!(request.headers()["urgency"], "normal");
    assert_eq!(request.headers()["topic"], topic.as_str());
    for bad in ["", "has space", &"x".repeat(33), "plus+slash/"] {
        assert!(
            crypto::request(
                &keys,
                &subscription,
                b"x".to_vec(),
                &crypto::Delivery {
                    ttl: Duration::from_secs(1),
                    urgency: "normal",
                    topic: Some(bad),
                },
            )
            .is_err(),
            "{bad:?}"
        );
    }
}
#[test]
fn ttl_urgency_and_topics_follow_the_notification_kind() {
    assert_eq!(delivery::ttl(Kind::Needs).as_secs(), 6 * 3600);
    assert_eq!(delivery::ttl(Kind::Finished).as_secs(), 3600);
    assert_eq!(delivery::ttl(Kind::Ended).as_secs(), 3600);
    assert_eq!(delivery::ttl(Kind::Checkpoint).as_secs(), 900);
    assert_eq!(delivery::ttl(Kind::Test).as_secs(), 600);
    assert_eq!(delivery::urgency(Kind::Needs), "high");
    assert_eq!(delivery::urgency(Kind::Test), "high");
    assert_eq!(delivery::urgency(Kind::Finished), "normal");
    assert_eq!(delivery::urgency(Kind::Ended), "normal");
    // Needs-you never collapses at the push service; status updates do, per
    // session, under a short URL-safe topic.
    assert_eq!(delivery::topic(Kind::Needs, "worker"), None);
    assert_eq!(delivery::topic(Kind::Test, ""), None);
    let a = delivery::topic(Kind::Finished, &"é".repeat(200)).unwrap();
    assert!(a.len() <= 32);
    assert!(
        a.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );
    assert_eq!(
        Some(a.clone()),
        delivery::topic(Kind::Ended, &"é".repeat(200))
    );
    assert_ne!(Some(a), delivery::topic(Kind::Finished, "other"));
}
#[tokio::test]
async fn preferences_revocation_proof_and_test_accounting_use_one_bounded_transport() {
    let root = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let valid = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let flag = valid.clone();
    let manager = Manager::open(
        root.path().into(),
        Arc::new(move |_| flag.load(std::sync::atomic::Ordering::SeqCst)),
        Arc::new(|_| false),
        fake.clone(),
        quick(),
    )
    .unwrap();
    let mut first = row("https://push.example/one");
    first["prefs"] = json!({"preview":false,"needs":false});
    first["tokenId"] = "forged".into();
    first["scope"] = "operator".into();
    first["delivery"] = json!({"delivered":99});
    first["client"] = "/m · iPhone\u{202E}evil".into();
    manager.subscribe(caller(), first.clone()).await.unwrap();
    let listed = &manager.list()["subscriptions"][0];
    assert_eq!(listed["tokenId"], "device-fingerprint");
    assert_eq!(listed["scope"], "triage");
    assert_eq!(listed["delivery"]["delivered"], 0, "history is the hub's");
    assert_eq!(listed["client"], "/m · iPhoneevil");
    assert_eq!(listed["service"], "push.example");
    assert_eq!(listed["prefs"]["needs"], false);
    assert!(listed.get("keys").is_none());
    let second = row("https://push.example/two");
    manager.subscribe(caller(), second.clone()).await.unwrap();
    manager.broadcast(event(Kind::Needs), "").await.unwrap();
    assert_eq!(fake.sent.lock().unwrap().len(), 1);
    let sent = fake.sent.lock().unwrap()[0].1.clone();
    assert!(sent["body"].as_str().unwrap().contains("private words"));
    assert_eq!(sent["kind"], "needs");
    assert_eq!(sent["at"], 1);
    assert!(sent["id"].is_string());
    fake.sent.lock().unwrap().clear();
    fake.statuses
        .lock()
        .unwrap()
        .insert("https://push.example/one".into(), 410);
    let response = manager.broadcast(event(Kind::Test), "").await.unwrap();
    assert_eq!(response["devices"], 2);
    assert_eq!(response["delivered"], 1);
    assert_eq!(response["gone"], 1);
    assert_eq!(manager.list()["subscriptions"].as_array().unwrap().len(), 1);
    let listed = &manager.list()["subscriptions"][0];
    assert_eq!(listed["delivery"]["delivered"], 2);
    assert_eq!(listed["delivery"]["lastStatus"], 201);
    assert!(listed["delivery"]["lastSuccess"].is_string());
    valid.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        manager.broadcast(event(Kind::Test), "").await.unwrap()["devices"],
        0
    );
    assert_eq!(manager.list()["subscriptions"][0]["revoked"], true);
    manager
        .revoke(crate::runtime::params::parse(json!({"endpoint":second["endpoint"]})).unwrap())
        .await
        .unwrap();
    assert!(
        manager.list()["subscriptions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}
#[tokio::test]
async fn history_persists_survives_resubscribe_and_resets_for_new_keys() {
    let root = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let manager = Manager::open(
        root.path().into(),
        Arc::new(|_| true),
        Arc::new(|_| false),
        fake.clone(),
        quick(),
    )
    .unwrap();
    let one = row("https://push.example/one");
    manager.subscribe(caller(), one.clone()).await.unwrap();
    manager.broadcast(event(Kind::Test), "").await.unwrap();
    manager.persist().await.unwrap();
    // The same subscription again (each page connect sends it) keeps history.
    manager.subscribe(caller(), one.clone()).await.unwrap();
    assert_eq!(
        manager.list()["subscriptions"][0]["delivery"]["delivered"],
        1
    );
    let on_disk: Value = serde_json::from_slice(
        &std::fs::read(root.path().join("push-subscriptions.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(on_disk[0]["delivery"]["delivered"], 1);
    drop(manager);
    let manager = Manager::open(
        root.path().into(),
        Arc::new(|_| true),
        Arc::new(|_| false),
        fake,
        quick(),
    )
    .unwrap();
    assert_eq!(
        manager.list()["subscriptions"][0]["delivery"]["delivered"],
        1
    );
    // New keys at the same endpoint are a new subscription.
    manager
        .subscribe(caller(), row("https://push.example/one"))
        .await
        .unwrap();
    assert_eq!(
        manager.list()["subscriptions"][0]["delivery"]["delivered"],
        0
    );
}
#[tokio::test]
async fn one_browser_keeps_one_subscription_per_pairing() {
    let root = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let manager = Manager::open(
        root.path().into(),
        Arc::new(|_| true),
        Arc::new(|_| false),
        fake.clone(),
        quick(),
    )
    .unwrap();
    let mut m = row("https://push.example/m");
    m["device"] = "browser-1".into();
    m["client"] = "/m · Android".into();
    let mut next = row("https://push.example/m-next");
    next["device"] = "browser-1".into();
    next["client"] = "/m-next · Android".into();
    let mut other_phone = row("https://push.example/other");
    other_phone["device"] = "browser-2".into();
    let mut other_pairing = row("https://push.example/other-pairing");
    other_pairing["device"] = "browser-1".into();
    manager.subscribe(caller(), m).await.unwrap();
    manager.subscribe(caller(), other_phone).await.unwrap();
    let mut other = caller();
    other.token_id = "another-pairing".into();
    manager.subscribe(other, other_pairing).await.unwrap();
    assert_eq!(
        manager.subscribe(caller(), next).await.unwrap()["replaced"],
        1
    );
    let endpoints: Vec<_> = manager.list()["subscriptions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["endpoint"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        endpoints,
        [
            "https://push.example/m-next",
            "https://push.example/other",
            "https://push.example/other-pairing"
        ]
    );
    // So one notification reaches that browser once.
    manager.broadcast(event(Kind::Test), "").await.unwrap();
    assert_eq!(
        fake.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(endpoint, _)| endpoint.contains("/m"))
            .count(),
        1
    );
}
#[tokio::test]
async fn keys_survive_restart_and_lost_keys_drop_only_unusable_subscriptions() {
    let root = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let manager = Manager::open(
        root.path().into(),
        Arc::new(|_| true),
        Arc::new(|_| false),
        fake.clone(),
        quick(),
    )
    .unwrap();
    let original = manager.keys.public_key.clone();
    manager
        .subscribe(caller(), row("https://push.example/one"))
        .await
        .unwrap();
    drop(manager);
    let manager = Manager::open(
        root.path().into(),
        Arc::new(|_| true),
        Arc::new(|_| false),
        fake.clone(),
        quick(),
    )
    .unwrap();
    assert_eq!(manager.keys.public_key, original);
    assert_eq!(manager.list()["subscriptions"].as_array().unwrap().len(), 1);
    drop(manager);
    std::fs::remove_file(root.path().join("vapid.json")).unwrap();
    let manager = Manager::open(
        root.path().into(),
        Arc::new(|_| true),
        Arc::new(|_| false),
        fake,
        quick(),
    )
    .unwrap();
    assert_ne!(manager.keys.public_key, original);
    assert!(
        manager.list()["subscriptions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}
#[test]
fn snapshot_edges_preferences_checkpoints_and_unicode_previews_match_source_contract() {
    let mut watcher = watch::Watcher::default();
    assert!(
        watcher
            .snapshot(&json!({"sessionId":"old","status":"ended"}), 0)
            .is_empty()
    );
    assert!(
        watcher
            .snapshot(
                &json!({"sessionId":"worker","ambientState":"idle","cwd":"/project"}),
                0
            )
            .is_empty()
    );
    assert!(
        watcher
            .snapshot(
                &json!({"sessionId":"worker","ambientState":"thinking","label":"Task"}),
                1000
            )
            .is_empty()
    );
    let events = watcher.snapshot(
        &json!({"sessionId":"worker","ambientState":"streaming","label":"Task"}),
        1_801_000,
    );
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| event.kind == Kind::Checkpoint));
    let blocked = json!({"sessionId":"worker","ambientState":"waiting_approval","label":"Task","pendingApproval":{"toolName":"Bash","toolInput":{"command":"build\n --check"}}});
    let events = watcher.snapshot(&blocked, 1_802_000);
    assert_eq!(events[0].detail, "Bash build --check");
    assert_eq!(events[0].at, 1_802_000);
    // Republishing the same request does not notify again.
    assert!(watcher.snapshot(&blocked, 1_803_000).is_empty());
    let events=watcher.snapshot(&json!({"sessionId":"worker","ambientState":"idle","label":"Task","conversation":[{"role":"assistant","content":"All done"}]}),1_804_000);
    assert_eq!(events[0].kind, Kind::Finished);
    assert_eq!(events[0].detail, "All done");
    assert_eq!(events[0].ran_for, 1_803_000);
    assert_eq!(watch::clip(&"😀".repeat(141)).chars().count(), 140);
    assert_eq!(
        watcher.snapshot(&json!({"sessionId":"worker","status":"ended"}), 1_805_000)[0].kind,
        Kind::Ended
    );
}
#[test]
fn a_new_request_while_still_blocked_notifies_and_a_republish_does_not() {
    let mut watcher = watch::Watcher::default();
    let approval = |id: &str, command: &str| {
        json!({"sessionId":"s","ambientState":"waiting_approval","pendingRequestId":id,
            "pendingApproval":{"toolName":"Bash","toolInput":{"command":command},"requestId":id}})
    };
    assert_eq!(watcher.snapshot(&approval("a", "ls"), 0).len(), 1);
    assert!(watcher.snapshot(&approval("a", "ls"), 1).is_empty());
    // Approval A replaced by B without leaving waiting_approval.
    let events = watcher.snapshot(&approval("b", "rm -rf build"), 2);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].request, "id:b");
    assert_eq!(watcher.blocked_on("s"), Some("id:b"));
    // An approval followed by a question.
    let question = json!({"sessionId":"s","ambientState":"waiting_input",
        "pendingQuestions":[{"question":"Which branch?"},{"question":"Squash?"},{"question":"Push?"}]});
    let events = watcher.snapshot(&question, 3);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].body, "Answer a question");
    assert_eq!(events[0].detail, "Which branch? +2 more");
    assert!(watcher.snapshot(&question, 4).is_empty());
    // No request id: a digest of the request itself.
    let mut watcher = watch::Watcher::default();
    let bare = |command: &str| {
        json!({"sessionId":"s","ambientState":"waiting_approval",
            "pendingApproval":{"toolName":"Bash","toolInput":{"command":command}}})
    };
    assert_eq!(watcher.snapshot(&bare("ls"), 0).len(), 1);
    assert!(watcher.snapshot(&bare("ls"), 1).is_empty());
    assert_eq!(watcher.snapshot(&bare("pwd"), 2).len(), 1);
}
#[test]
fn questions_read_both_shapes_and_mcp_servers_name_themselves() {
    let mut watcher = watch::Watcher::default();
    let old = json!({"sessionId":"a","ambientState":"waiting_input",
        "pendingQuestions":{"questions":[{"question":"Deploy now?"}]}});
    assert_eq!(watcher.snapshot(&old, 0)[0].detail, "Deploy now?");
    let elicitation = json!({"sessionId":"b","ambientState":"waiting_input",
        "pendingQuestionSource":"elicitation","elicitationServer":"github",
        "pendingQuestions":[{"question":"Pick a repo","elicitation":"github"}]});
    let events = watcher.snapshot(&elicitation, 0);
    assert_eq!(events[0].body, "github asks for input");
    assert_eq!(events[0].detail, "Pick a repo");
}
#[test]
fn rows_without_ambient_state_change_nothing_and_runs_count_from_their_start() {
    let mut watcher = watch::Watcher::default();
    let row = |ambient: &str| json!({"sessionId":"s","ambientState":ambient});
    assert!(watcher.snapshot(&row("thinking"), 1_000).is_empty());
    // A sparse row (no ambientState) is not "idle" and not a new run.
    assert!(
        watcher
            .snapshot(&json!({"sessionId":"s","label":"renamed"}), 2_000)
            .is_empty()
    );
    let needs = json!({"sessionId":"s","ambientState":"waiting_approval",
        "pendingApproval":{"toolName":"Bash","toolInput":{"command":"ls"}}});
    assert_eq!(watcher.snapshot(&needs, 120_000).len(), 1);
    assert!(
        watcher
            .snapshot(&json!({"sessionId":"s","status":"active"}), 121_000)
            .is_empty()
    );
    assert!(watcher.snapshot(&needs, 122_000).is_empty(), "same request");
    // Approved at 200s: the run goes on; it did not start at the approval.
    assert!(watcher.snapshot(&row("streaming"), 200_000).is_empty());
    let events = watcher.snapshot(&row("idle"), 301_000);
    assert_eq!(events[0].kind, Kind::Finished);
    assert_eq!(events[0].ran_for, 300_000);
    assert_eq!(events[0].body, "Ran for 5m");
    // A run that starts blocked still counts from its first row.
    assert!(watcher.snapshot(&needs, 400_000).len() == 1);
    assert!(watcher.snapshot(&row("thinking"), 430_000).is_empty());
    assert_eq!(watcher.snapshot(&row("idle"), 460_000)[0].ran_for, 60_000);
}
#[test]
fn a_held_site_is_asked_about_once() {
    let mut watcher = watch::Watcher::default();
    let row = |ambient: &str, ask: Value| json!({"sessionId":"s","label":"api","ambientState":ambient,"browserAsk":ask});
    let ask = |id: &str, site: &str| json!({"id":id,"site":site,"at":1});
    assert!(
        watcher
            .snapshot(&row("thinking", Value::Null), 0)
            .is_empty()
    );
    let one = row("thinking", ask("1", "https://one.test"));
    let events = watcher.snapshot(&one, 1_000);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, Kind::Needs);
    assert_eq!(events[0].body, "Allow a site in its browser?");
    assert_eq!(events[0].detail, "https://one.test");
    assert!(watcher.snapshot(&one, 2_000).is_empty(), "a republish");
    let two = row("streaming", ask("2", "https://two.test"));
    assert_eq!(watcher.snapshot(&two, 3_000).len(), 1, "another site");
    // Answered: the turn goes on, and still ends as one.
    assert!(
        watcher
            .snapshot(&row("thinking", Value::Null), 4_000)
            .is_empty()
    );
    let landed = watcher.snapshot(&row("idle", Value::Null), 60_000);
    assert_eq!(landed[0].kind, Kind::Finished);
}
#[test]
fn a_turn_that_did_not_finish_never_landed() {
    let row = |ambient: &str, turn: Value| {
        json!({"sessionId":"s","label":"api","ambientState":ambient,"lastTurn":turn,
            "conversation":[{"role":"assistant","content":"half an answer"}]})
    };
    let ended = |outcome: &str, reason: &str, last: &str| {
        let mut watcher = watch::Watcher::default();
        watcher.snapshot(&row("thinking", Value::Null), 0);
        let mut row = row("idle", json!({"outcome":outcome,"reason":reason,"at":1}));
        if last == "ended" {
            row["status"] = "ended".into();
        }
        let mut events = watcher.snapshot(&row, 5_000);
        assert!(events.len() <= 1);
        events.pop()
    };
    for last in ["idle", "ended"] {
        for (outcome, reason, title) in [
            ("failed", "API Error: 529", "api failed"),
            ("limit", "You've hit your limit", "api hit a usage limit"),
            ("sign_in", "401 token=abc123", "api needs a sign-in"),
            (
                "blocked",
                "Auto mode blocked Bash: git push (Skips review)",
                "api was blocked",
            ),
        ] {
            let event = ended(outcome, reason, last).unwrap();
            assert_eq!((event.kind, event.title.as_str()), (Kind::Failed, title));
            assert_eq!(event.body, "After 5s");
            assert!(!event.detail.contains("half an answer"));
            assert!(!event.detail.contains("abc123"));
            // Short as it was, it is sent.
            assert!(Preferences::default().wants(&event, chrono::Utc::now()));
        }
    }
    assert!(ended("stopped", "", "idle").is_none());
    assert_eq!(ended("stopped", "", "ended").unwrap().kind, Kind::Ended);
    let landed = ended("finished", "", "idle").unwrap();
    assert_eq!(landed.title, "api landed");
    assert_eq!(landed.detail, "half an answer");
}
#[test]
fn going_on_after_a_limit_is_said_once() {
    let mut watcher = watch::Watcher::default();
    let row = |ambient: &str, continued: Value| json!({"sessionId":"s","label":"api","ambientState":ambient,"continuedAt":continued});
    assert!(
        watcher
            .snapshot(&row("idle", json!(1_000)), 900_000)
            .is_empty(),
        "of a life before this hub's"
    );
    let events = watcher.snapshot(&row("idle", json!(950_000)), 950_100);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, Kind::Resumed);
    assert_eq!(events[0].title, "api goes on");
    assert!(Preferences::default().wants(&events[0], chrono::Utc::now()));
    assert!(
        watcher
            .snapshot(&row("thinking", json!(950_000)), 950_200)
            .is_empty()
    );
}
#[test]
fn labels_and_previews_are_inert_and_redacted() {
    let mut watcher = watch::Watcher::default();
    let events = watcher.snapshot(
        &json!({"sessionId":"s","ambientState":"waiting_approval",
            "label":"pay\u{202E}lacol\u{2066}x\u{200B}y\u{FEFF}",
            "pendingApproval":{"toolName":"Bash","toolInput":{"command":"export GITHUB_TOKEN=abc123 && run"}}}),
        0,
    );
    assert_eq!(events[0].title, "paylacolxy needs you");
    assert!(!events[0].detail.contains("abc123"), "{}", events[0].detail);
    assert_eq!(watch::inert("a\u{0007}b\u{2069}c"), "a bc");
    assert_eq!(watch::inert("❤\u{FE0F}"), "❤\u{FE0F}");
}
#[test]
fn every_secret_shape_is_masked_in_previews() {
    for (text, secret) in [
        ("export API_KEY=hunter2", "hunter2"),
        ("DB_PASS=hunter2 ./run", "hunter2"),
        ("MY-SERVICE-TOKEN=hunter2", "hunter2"),
        ("client_secret: hunter2", "hunter2"),
        ("PASSWORD='hunter2'", "hunter2"),
        (r#"{"password":"hunter2"}"#, "hunter2"),
        (r#"{"password" : "hunter2"}"#, "hunter2"),
        (r#"{"apiKey":"hunter2","user":"bob"}"#, "hunter2"),
        ("password\":\"hunter2", "hunter2"),
        ("curl -H 'X-API-Key: hunter2' https://api", "hunter2"),
        ("curl -H \"X-Auth-Token: hunter2\" x", "hunter2"),
        ("Authorization: Bearer hunter2abc", "hunter2abc"),
        ("Authorization: Basic aHVudGVyMg==", "aHVudGVyMg=="),
        ("bearer hunter2xyz", "hunter2xyz"),
        ("git clone https://bob:hunter2@github.com/x", "hunter2"),
        ("postgres://app:hunter2@db:5432/x", "hunter2"),
        ("psql --password hunter2", "hunter2"),
        ("tool --token=hunter2", "hunter2"),
        ("vault --client-secret hunter2", "hunter2"),
        ("mysql -u root -phunter2 db", "hunter2"),
        ("mysqldump -uroot -phunter2 db", "hunter2"),
        ("sshpass -p hunter2 ssh host", "hunter2"),
        ("sshpass -phunter2 ssh host", "hunter2"),
        ("curl -u bob:hunter2 https://api", "hunter2"),
        ("curl --user bob:hunter2 https://api", "hunter2"),
        ("aws configure set aws_secret_access_key hunter2", "hunter2"),
        ("set github_token hunter2", "hunter2"),
        (
            "key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123",
            "sk-ant-api03",
        ),
        ("ghp_abcdefghijklmnopqrstuvwxyz0123456789", "ghp_"),
        ("export GPG_PASSPHRASE=hunter2", "hunter2"),
        ("passphrase: hunter2", "hunter2"),
        ("gpg --batch --passphrase hunter2 -d x", "hunter2"),
        ("curl -H 'Cookie: session=hunter2; theme=dark' x", "hunter2"),
        ("Cookie: theme=dark; session=hunter2", "hunter2"),
        ("Set-Cookie: id=hunter2; Path=/; HttpOnly", "hunter2"),
        ("curl --cookie session=hunter2 https://x", "hunter2"),
        ("curl -su bob:hunter2 https://api", "hunter2"),
        ("curl -ksu bob:hunter2 https://api", "hunter2"),
        ("docker login -u bob -p hunter2 registry.example", "hunter2"),
        (
            "docker login --password hunter2 registry.example",
            "hunter2",
        ),
        ("podman login -p hunter2 quay.io", "hunter2"),
        ("redis-cli -h cache -a hunter2 ping", "hunter2"),
        ("htpasswd -b .htpasswd bob hunter2", "hunter2"),
        ("htpasswd -cbB .htpasswd bob hunter2", "hunter2"),
        ("htpasswd -c -b -C 10 .htpasswd bob hunter2", "hunter2"),
        (r#"{"password" => "hunter2"}"#, "hunter2"),
        ("'api_key' => 'hunter2'", "hunter2"),
    ] {
        let masked = watch::redact(text);
        assert!(!masked.contains(secret), "{text} -> {masked}");
        assert!(masked.contains("[redacted]"), "{text} -> {masked}");
    }
    // Ordinary commands keep their words.
    for text in [
        "mkdir -p build/out",
        "ssh -p 2222 host",
        "cargo build --release",
        "gcc -pthread main.c",
        "the token expired yesterday",
        "monkey: banana",
        "docker login registry.example",
        "docker run -p 8080:80 nginx",
        "htpasswd -n bob",
        "ls -lu notes.txt",
    ] {
        assert_eq!(watch::redact(text), text);
    }
}
#[test]
fn invisible_characters_cannot_split_a_credential_name() {
    for text in [
        "PASS\u{200B}WORD=hunter2",
        "API\u{202E}_KEY=hunter2",
        "pass\u{2066}word: hunter2",
        "client_\u{FEFF}secret: hunter2",
        "Author\u{200D}ization: Bearer hunter2",
        "tool --pass\u{2060}word hunter2",
    ] {
        let masked = watch::redact(text);
        assert!(!masked.contains("hunter2"), "{text:?} -> {masked}");
        assert!(!watch::clip(&masked).contains("hunter2"), "{text:?}");
    }
    // And through a needs-you preview, end to end.
    let mut watcher = watch::Watcher::default();
    let events = watcher.snapshot(
        &json!({"sessionId":"s","ambientState":"waiting_approval",
            "pendingApproval":{"toolName":"Bash","toolInput":{"command":"PASS\u{200B}WORD=hunter2 ./run"}}}),
        0,
    );
    assert_eq!(events.len(), 1);
    assert!(
        !events[0].detail.contains("hunter2"),
        "{}",
        events[0].detail
    );
}
#[test]
fn payloads_stay_under_the_cap_dropping_the_preview_first() {
    let mut big = event(Kind::Needs);
    big.detail = "d".repeat(4000);
    let bytes = delivery::payload(&big, &Preferences::default(), "id");
    assert!(bytes.len() <= delivery::MAX_PAYLOAD);
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["body"], "safe body", "the preview went first");
    assert_eq!(value["title"], "repo");
    big.title = "t".repeat(5000);
    big.body = "é".repeat(3000);
    let bytes = delivery::payload(&big, &Preferences::default(), "id");
    assert!(bytes.len() <= delivery::MAX_PAYLOAD, "{}", bytes.len());
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(value["title"].as_str().unwrap().ends_with('…'));
    assert_eq!(value["sessionId"], "worker");
    let small = delivery::payload(&event(Kind::Needs), &Preferences::default(), "id");
    let value: Value = serde_json::from_slice(&small).unwrap();
    assert_eq!(value["body"], "safe body — private words");
}
#[test]
fn lag_resync_reads_every_row_in_both_reply_shapes() {
    let mut watcher = watch::Watcher::default();
    watcher.snapshot(&json!({"sessionId":"a","ambientState":"thinking"}), 0);
    let rows = json!([
        {"sessionId":"a","ambientState":"idle"},
        {"sessionId":"b","ambientState":"waiting_input","pendingQuestions":[{"question":"Go?"}]},
        {"sessionId":"c","ambientState":"idle"}
    ]);
    let events = watcher.resync(&rows, 90_000);
    let kinds: Vec<_> = events
        .iter()
        .map(|e| (e.session.as_str(), e.kind))
        .collect();
    assert_eq!(kinds, [("a", Kind::Finished), ("b", Kind::Needs)]);
    assert!(watcher.resync(&rows, 91_000).is_empty());
    let fleet = json!({"rows":[{"sessionId":"c","ambientState":"waiting_approval",
        "pendingApproval":{"toolName":"Edit","toolInput":{"file_path":"x"}}}]});
    assert_eq!(watcher.resync(&fleet, 92_000).len(), 1);
}
#[tokio::test]
async fn a_lagged_observer_re_reads_sessions_and_notifies() {
    let root = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let manager = Manager::open(
        root.path().into(),
        Arc::new(|_| true),
        Arc::new(|_| false),
        fake.clone(),
        quick(),
    )
    .unwrap();
    manager
        .subscribe(caller(), row("https://push.example/one"))
        .await
        .unwrap();
    manager.observe(&json!({"sessionId":"w","ambientState":"thinking"}));
    let missed = manager
        .catch_up(|| async {
            Ok(json!([{"sessionId":"w","ambientState":"waiting_approval",
                "pendingApproval":{"toolName":"Bash","toolInput":{"command":"ls"}}}]))
        })
        .await;
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0].kind, Kind::Needs);
    assert!(manager.current(&missed[0]));
    manager.broadcast(missed[0].clone(), "").await.unwrap();
    assert_eq!(fake.sent.lock().unwrap()[0].1["kind"], "needs");
    assert!(
        manager
            .catch_up(|| async { Err(anyhow!("hub busy")) })
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn runtime_rpc_scope_and_subscription_identity_are_server_owned_without_sending() {
    let root = tempfile::tempdir().unwrap();
    let tokens = root.path().join("tokens.json");
    let view = crate::auth::mint(&tokens, crate::auth::Scope::View, "view").unwrap();
    let triage = crate::auth::mint(&tokens, crate::auth::Scope::Triage, "phone").unwrap();
    let mut options = Options::default();
    options.token = "host-fixture".into();
    options.scoped_tokens = Some(tokens.clone());
    options.push_dir = Some(root.path().into());
    let hub = crate::Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let owner = Client::connect(&hub.handle()).await.unwrap();
    let viewer = Client::from_connection(
        hub.handle()
            .connect_authenticated(view.token, false)
            .await
            .unwrap(),
    );
    let phone = Client::from_connection(
        hub.handle()
            .connect_authenticated(triage.token.clone(), false)
            .await
            .unwrap(),
    );
    let subscription = row("https://push.example/no-live-delivery");
    let key = viewer.call("push.key", Value::Null).await.unwrap();
    assert_eq!(key.as_object().unwrap().len(), 1);
    assert!(key["publicKey"].is_string());
    assert!(
        viewer
            .call("push.subscribe", subscription.clone())
            .await
            .is_err()
    );
    phone
        .call("push.subscribe", subscription.clone())
        .await
        .unwrap();
    assert!(phone.call("push.list", Value::Null).await.is_err());
    // A phone may test only its own device, by endpoint: one stored under
    // another pairing is refused like one that was never stored.
    let second = crate::auth::mint(&tokens, crate::auth::Scope::Triage, "tablet").unwrap();
    let tablet = Client::from_connection(
        hub.handle()
            .connect_authenticated(second.token, false)
            .await
            .unwrap(),
    );
    tablet
        .call("push.subscribe", row("https://push.example/tablet"))
        .await
        .unwrap();
    for endpoint in [
        "https://push.example/someone-else",
        "https://push.example/tablet",
    ] {
        let refused = phone
            .call("push.test", json!({"endpoint":endpoint}))
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("not subscribed"), "{endpoint}");
    }
    assert!(
        tablet
            .call(
                "push.test",
                json!({"endpoint":"https://push.example/no-live-delivery"})
            )
            .await
            .is_err()
    );
    let listing = owner.call("push.list", Value::Null).await.unwrap();
    assert_eq!(
        listing["subscriptions"][0]["tokenId"],
        crate::auth::fingerprint(&triage.token)
    );
    assert_eq!(listing["subscriptions"][0]["scope"], "triage");
    assert_eq!(listing["subscriptions"][0]["service"], "push.example");
    crate::auth::revoke(&tokens, &triage.token).unwrap();
    assert_eq!(
        owner.call("push.list", Value::Null).await.unwrap()["subscriptions"][0]["revoked"],
        true
    );
    assert_eq!(
        owner
            .call(
                "push.revoke",
                json!({"tokenId":crate::auth::fingerprint(&triage.token)})
            )
            .await
            .unwrap()["removed"],
        1
    );
    hub.shutdown().unwrap();
}
#[tokio::test]
async fn a_ticket_change_reaches_only_devices_that_may_decide_it() {
    let root = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let may = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = may.clone();
    let manager = Manager::open(
        root.path().into(),
        Arc::new(|_| true),
        Arc::new(move |id| {
            id == "device-fingerprint" && flag.load(std::sync::atomic::Ordering::SeqCst)
        }),
        fake.clone(),
        quick(),
    )
    .unwrap();
    manager
        .subscribe(caller(), row("https://push.example/phone"))
        .await
        .unwrap();
    let other = Caller {
        token_id: "another".into(),
        ..caller()
    };
    manager
        .subscribe(other, row("https://push.example/other"))
        .await
        .unwrap();
    let proposal = json!({"proposals": [{"id": "p1", "state": "pending", "created": 5,
        "session": {"id": "worker", "name": "Fix login"},
        "write": {"op": "comment", "key": "PROJ-7", "body": "private words"}}]});
    let mut fresh = manager.tickets.lock().unwrap().read(&proposal, 0, 9);
    let event = fresh.pop().unwrap();
    let devices = manager.broadcast(event.clone(), "").await.unwrap()["devices"].clone();
    assert_eq!(devices, 0, "off until the owner lets a device decide");
    may.store(true, std::sync::atomic::Ordering::SeqCst);
    manager.broadcast(event.clone(), "").await.unwrap();
    {
        let sent = fake.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "https://push.example/phone");
        let message = &sent[0].1;
        assert_eq!(message["kind"], "ticket");
        assert_eq!(message["proposalId"], "p1");
        assert_eq!(message["sessionId"], "worker");
        assert!(message["title"].as_str().unwrap().contains("PROJ-7"));
        assert!(message["body"].as_str().unwrap().contains("Fix login"));
        assert!(!message.to_string().contains("private words"));
    }
    // Decided meanwhile: a retry says nothing more.
    assert!(manager.current(&event));
    manager
        .tickets
        .lock()
        .unwrap()
        .read(&json!({"proposals": []}), 0, 10);
    assert!(!manager.current(&event));
    // A kind of its own to turn off.
    let mut quiet = row("https://push.example/phone");
    quiet["prefs"] = json!({"tickets": false});
    manager.subscribe(caller(), quiet).await.unwrap();
    assert_eq!(manager.broadcast(event, "").await.unwrap()["devices"], 0);
}
#[test]
fn quiet_hours_follow_the_phones_clock() {
    let quiet = |from, to, tz: &str, offset_min| Quiet {
        from,
        to,
        tz: tz.into(),
        offset_min,
    };
    let at = |text: &str| text.parse::<chrono::DateTime<chrono::Utc>>().unwrap();
    // 22:00 to 07:00 in New York: 03:00 to 12:00 UTC in winter, an hour
    // earlier in summer.
    let night = quiet(22 * 60, 7 * 60, "America/New_York", -300);
    for (when, covered) in [
        ("2026-01-10T02:59:59Z", false),
        ("2026-01-10T03:00:00Z", true),
        ("2026-01-10T11:59:59Z", true),
        ("2026-01-10T12:00:00Z", false),
        ("2026-07-10T02:00:00Z", true),
        ("2026-07-10T11:00:00Z", false),
    ] {
        assert_eq!(night.covers(at(when)), covered, "{when}");
    }
    // Within one day, in a zone only the phone knows.
    let lunch = quiet(12 * 60, 13 * 60, "Mars/Base", 330);
    assert!(lunch.covers(at("2026-01-10T06:30:00Z")));
    assert!(!lunch.covers(at("2026-01-10T07:30:00Z")));
    // The same times: never.
    assert!(!quiet(0, 0, "UTC", 0).covers(at("2026-01-10T00:00:00Z")));
}
#[tokio::test]
async fn a_phone_mutes_a_session_and_its_sound_and_keeps_quiet_hours() {
    let root = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let manager = Manager::open(
        root.path().into(),
        Arc::new(|_| true),
        Arc::new(|_| false),
        fake.clone(),
        quick(),
    )
    .unwrap();
    let sent = || std::mem::take(&mut *fake.sent.lock().unwrap());
    let session = event(Kind::Needs).session;
    let mut phone = row("https://push.example/one");
    phone["device"] = "phone-0001".into();
    phone["prefs"] = json!({"sound": false, "muted": ["other"]});
    manager.subscribe(caller(), phone.clone()).await.unwrap();
    manager.broadcast(event(Kind::Needs), "").await.unwrap();
    assert_eq!(sent()[0].1["silent"], true);

    phone["prefs"] = json!({"sound": true, "muted": ["other", session]});
    manager.subscribe(caller(), phone.clone()).await.unwrap();
    manager.broadcast(event(Kind::Needs), "").await.unwrap();
    assert!(sent().is_empty(), "muted");
    // `/m` takes the subscription over without a word about either.
    let mut older = row("https://push.example/two");
    older["device"] = "phone-0001".into();
    older["prefs"] = json!({"needs": true});
    manager.subscribe(caller(), older).await.unwrap();
    manager.broadcast(event(Kind::Needs), "").await.unwrap();
    assert!(sent().is_empty(), "still muted");
    manager.broadcast(event(Kind::Test), "").await.unwrap();
    assert!(sent()[0].1.get("silent").is_none());

    phone["prefs"] = json!({"muted": [],
        "quiet": {"from": 0, "to": 1440, "tz": "UTC", "offsetMin": 0}});
    manager.subscribe(caller(), phone.clone()).await.unwrap();
    manager.broadcast(event(Kind::Needs), "").await.unwrap();
    assert!(sent().is_empty(), "quiet hours");
    manager.broadcast(event(Kind::Test), "").await.unwrap();
    assert_eq!(sent().len(), 1, "a test is sent in quiet hours");
    phone["prefs"] = json!({"quiet": {"from": 0, "to": 0}});
    manager.subscribe(caller(), phone).await.unwrap();
    manager.broadcast(event(Kind::Needs), "").await.unwrap();
    assert_eq!(sent().len(), 1);
}
/// A phone paired with a linked machine too hears of it from that machine.
#[tokio::test]
async fn a_linked_machine_the_phone_hears_from_itself_is_skipped() {
    let root = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let manager = Manager::open(
        root.path().into(),
        Arc::new(|_| true),
        Arc::new(|_| false),
        fake.clone(),
        quick(),
    )
    .unwrap();
    let mut phone = row("https://push.example/one");
    phone["prefs"] = json!({"skipHosts": ["den", ""]});
    manager.subscribe(caller(), phone.clone()).await.unwrap();
    for (host, expected) in [("den", 0), ("work", 1), ("", 1)] {
        manager.broadcast(event(Kind::Needs), host).await.unwrap();
        let sent = std::mem::take(&mut *fake.sent.lock().unwrap());
        assert_eq!(sent.len(), expected, "{host}");
    }
    phone["prefs"] = json!({"skipHosts": []});
    manager.subscribe(caller(), phone).await.unwrap();
    manager.broadcast(event(Kind::Needs), "den").await.unwrap();
    assert_eq!(fake.sent.lock().unwrap().len(), 1);
}
#[test]
fn muted_sessions_are_bounded_and_the_oldest_go_first() {
    let muted = (0..MUTED + 5).map(|n| n.to_string()).collect();
    let prefs = Preferences {
        muted: Some(muted),
        ..Default::default()
    };
    let kept = prefs.over(None).muted.unwrap();
    assert_eq!((kept.len(), kept[0].as_str()), (MUTED, "5"));
}
