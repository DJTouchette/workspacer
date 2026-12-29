//! Delivery through the real HTTP transport against a local fake push
//! service: statuses, `Retry-After`, pruning, slow devices, headers and the
//! stale needs-you retry.
use super::tests::{caller, quick, row};
use super::*;
use axum::{body::Bytes, http::HeaderMap, http::Uri, response::Response};
use std::collections::VecDeque;
use std::time::Instant;

#[derive(Clone)]
enum Answer {
    Status(u16, Option<&'static str>),
    Hang,
}
struct Seen {
    path: String,
    headers: HeaderMap,
    body: usize,
    at: Instant,
}
#[derive(Clone, Default)]
struct Service {
    /// Answers per path, in order; the last one repeats.
    plan: Arc<Mutex<BTreeMap<String, VecDeque<Answer>>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
}
impl Service {
    fn answer(&self, path: &str, answers: &[Answer]) {
        self.plan
            .lock()
            .unwrap()
            .insert(path.into(), answers.iter().cloned().collect());
    }
    fn hits(&self, path: &str) -> Vec<Instant> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|seen| seen.path == path)
            .map(|seen| seen.at)
            .collect()
    }
    async fn start(&self) -> String {
        let service = self.clone();
        let app = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
            let service = service.clone();
            async move {
                service.seen.lock().unwrap().push(Seen {
                    path: uri.path().into(),
                    headers,
                    body: body.len(),
                    at: Instant::now(),
                });
                let answer = service
                    .plan
                    .lock()
                    .unwrap()
                    .get_mut(uri.path())
                    .and_then(|queue| {
                        if queue.len() > 1 {
                            queue.pop_front()
                        } else {
                            queue.front().cloned()
                        }
                    })
                    .unwrap_or(Answer::Status(201, None));
                match answer {
                    Answer::Hang => std::future::pending::<Response>().await,
                    Answer::Status(status, retry_after) => {
                        let mut response = Response::builder().status(status);
                        if let Some(value) = retry_after {
                            response = response.header("retry-after", value);
                        }
                        response.body(axum::body::Body::empty()).unwrap()
                    }
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{address}")
    }
}

async fn manager(service: &Service, policy: Policy) -> (tempfile::TempDir, Arc<Manager>) {
    let origin = service.start().await;
    let root = tempfile::tempdir().unwrap();
    let sender = Network {
        client: reqwest::Client::builder().build().unwrap(),
        origin: Some(origin),
    };
    let manager = Manager::open(
        root.path().into(),
        Arc::new(|_| true),
        Arc::new(|_| false),
        Arc::new(sender),
        policy,
    )
    .unwrap();
    (root, manager)
}
fn test_event() -> Notification {
    Notification {
        kind: Kind::Test,
        title: "Workspacer".into(),
        body: "test".into(),
        detail: String::new(),
        session: String::new(),
        ran_for: 0,
        at: 1,
        request: String::new(),
        generation: 0,
    }
}
fn listed(manager: &Manager, endpoint: &str) -> Option<Value> {
    manager.list()["subscriptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["endpoint"] == endpoint)
        .cloned()
}

#[tokio::test]
async fn statuses_decide_retry_prune_or_give_up() {
    let service = Service::default();
    let (_root, manager) = manager(&service, quick()).await;
    use Answer::Status;
    let cases: [(&str, Vec<Answer>, usize, Option<Ending>); 12] = [
        ("ok", vec![Status(201, None)], 1, Some(Ending::Delivered)),
        ("gone", vec![Status(410, None)], 1, None),
        ("missing", vec![Status(404, None)], 1, None),
        ("bad", vec![Status(400, None)], 1, Some(Ending::Failed)),
        ("auth", vec![Status(401, None)], 1, Some(Ending::Failed)),
        (
            "forbidden",
            vec![Status(403, None)],
            1,
            Some(Ending::Failed),
        ),
        ("large", vec![Status(413, None)], 1, Some(Ending::Failed)),
        (
            "busy",
            vec![Status(429, None), Status(201, None)],
            2,
            Some(Ending::Delivered),
        ),
        (
            "flaky",
            vec![
                Status(500, None),
                Status(502, None),
                Status(504, None),
                Status(201, None),
            ],
            4,
            Some(Ending::Delivered),
        ),
        ("down", vec![Status(503, None)], 4, Some(Ending::Failed)),
        (
            "too-long",
            vec![Status(503, Some("121")), Status(201, None)],
            1,
            Some(Ending::Failed),
        ),
        ("teapot", vec![Status(418, None)], 1, Some(Ending::Failed)),
    ];
    for (name, answers, _, _) in &cases {
        service.answer(&format!("/{name}"), answers);
        manager
            .subscribe(caller(), row(&format!("https://push.example/{name}")))
            .await
            .unwrap();
    }
    let reply = manager.broadcast(test_event(), "").await.unwrap();
    assert_eq!(reply["devices"], 12);
    assert_eq!(reply["delivered"], 3);
    assert_eq!(reply["gone"], 2);
    assert_eq!(reply["failed"], 7);
    for (name, _, attempts, ending) in &cases {
        assert_eq!(
            service.hits(&format!("/{name}")).len(),
            *attempts,
            "{name} attempts"
        );
        let endpoint = format!("https://push.example/{name}");
        let row = listed(&manager, &endpoint);
        match ending {
            None => assert!(row.is_none(), "{name} is pruned"),
            Some(Ending::Delivered) => {
                assert_eq!(row.unwrap()["delivery"]["delivered"], 1, "{name}")
            }
            Some(_) => {
                let delivery = row.unwrap()["delivery"].clone();
                assert_eq!(delivery["failures"], 1, "{name}");
                assert!(delivery["lastError"].is_string(), "{name}");
                assert!(delivery["lastFailure"].is_string(), "{name}");
            }
        }
    }
    let too_long = listed(&manager, "https://push.example/too-long").unwrap();
    assert!(
        too_long["delivery"]["lastError"]
            .as_str()
            .unwrap()
            .contains("121s"),
        "{too_long}"
    );
    assert_eq!(too_long["delivery"]["lastStatus"], 503);
}

#[tokio::test]
async fn retry_after_is_honoured_when_it_asks_for_longer() {
    let service = Service::default();
    // Nothing here hangs, so a generous timeout: `quick()`'s 500ms let a slow
    // macOS runner time out the second answer and retry a third time.
    let policy = Policy {
        timeout: Duration::from_secs(10),
        ..quick()
    };
    let (_root, manager) = manager(&service, policy).await;
    service.answer(
        "/later",
        &[Answer::Status(503, Some("1")), Answer::Status(201, None)],
    );
    manager
        .subscribe(caller(), row("https://push.example/later"))
        .await
        .unwrap();
    assert_eq!(
        manager.broadcast(test_event(), "").await.unwrap()["delivered"],
        1
    );
    let hits = service.hits("/later");
    assert_eq!(hits.len(), 2);
    assert!(hits[1] - hits[0] >= Duration::from_millis(900));
    let now = chrono::DateTime::parse_from_rfc3339("2026-12-05T10:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    assert_eq!(
        delivery::retry_after("Sat, 05 Dec 2026 10:00:30 GMT", now),
        Some(Duration::from_secs(30))
    );
    assert_eq!(
        delivery::retry_after("Sat, 05 Dec 2026 09:00:00 GMT", now),
        Some(Duration::ZERO)
    );
    assert_eq!(
        delivery::retry_after(" 7 ", now),
        Some(Duration::from_secs(7))
    );
    assert_eq!(delivery::retry_after("soon", now), None);
    // The production schedule: 2 s, 8 s, 30 s, four attempts in all.
    let policy = Policy::default();
    assert_eq!(policy.attempts(), 4);
    let transport = Err(Failure::Transport("reset".into()));
    let waits: Vec<_> = (1..=3)
        .map(
            |attempt| match delivery::judge(&transport, attempt, &policy, now) {
                Verdict::Retry { wait, .. } => wait.as_secs(),
                other => panic!("{other:?}"),
            },
        )
        .collect();
    assert_eq!(waits, [2, 8, 30]);
    assert!(matches!(
        delivery::judge(&transport, 4, &policy, now),
        Verdict::Failed { .. }
    ));
    let asked = Ok(Reply {
        status: 429,
        retry_after: Some("60".into()),
    });
    assert!(matches!(
        delivery::judge(&asked, 1, &policy, now),
        Verdict::Retry { wait, .. } if wait == Duration::from_secs(60)
    ));
    assert!(matches!(
        delivery::judge(&Err(Failure::Build("bad key".into())), 1, &policy, now),
        Verdict::Failed { .. }
    ));
}

#[tokio::test]
async fn refused_credentials_are_kept_until_they_keep_failing() {
    let service = Service::default();
    let (_root, manager) = manager(&service, quick()).await;
    service.answer("/refused", &[Answer::Status(403, None)]);
    let endpoint = "https://push.example/refused";
    manager.subscribe(caller(), row(endpoint)).await.unwrap();
    for strike in 1..AUTH_STRIKES {
        manager.broadcast(test_event(), "").await.unwrap();
        let row = listed(&manager, endpoint).expect("a 403 does not prune");
        assert_eq!(row["delivery"]["failures"], strike);
        assert_eq!(row["delivery"]["lastStatus"], 403);
    }
    manager.broadcast(test_event(), "").await.unwrap();
    assert!(listed(&manager, endpoint).is_none());
}

#[tokio::test]
async fn a_hung_push_service_does_not_delay_other_devices() {
    let service = Service::default();
    let policy = Policy {
        waits: vec![Duration::from_millis(10); 3],
        timeout: Duration::from_millis(400),
        max_retry_after: Duration::from_secs(120),
    };
    let (_root, manager) = manager(&service, policy).await;
    service.answer("/hung", &[Answer::Hang]);
    manager
        .subscribe(caller(), row("https://push.example/hung"))
        .await
        .unwrap();
    manager
        .subscribe(caller(), row("https://push.example/fine"))
        .await
        .unwrap();
    let started = Instant::now();
    let running = {
        let manager = manager.clone();
        tokio::spawn(async move { manager.broadcast(test_event(), "").await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(service.hits("/fine").len(), 1);
    assert!(service.hits("/fine")[0] - started < Duration::from_millis(300));
    assert_eq!(
        listed(&manager, "https://push.example/fine").unwrap()["delivery"]["delivered"],
        1,
        "recorded before the hung device gives up"
    );
    let reply = running.await.unwrap().unwrap();
    assert_eq!(reply["delivered"], 1);
    assert_eq!(reply["failed"], 1);
    assert_eq!(service.hits("/hung").len(), 4);
    let hung = listed(&manager, "https://push.example/hung").unwrap();
    assert!(
        hung["delivery"]["lastError"]
            .as_str()
            .unwrap()
            .contains("did not answer"),
        "{hung}"
    );
}

#[tokio::test]
async fn requests_carry_kind_headers_vapid_claims_and_a_capped_payload() {
    let service = Service::default();
    let (_root, manager) = manager(&service, quick()).await;
    manager
        .subscribe(caller(), row("https://push.example:8443/device"))
        .await
        .unwrap();
    manager.observe(&json!({"sessionId":"w","ambientState":"thinking"}));
    let mut needs = manager.observe(&json!({"sessionId":"w","ambientState":"waiting_approval",
        "pendingApproval":{"toolName":"Bash","toolInput":{"command":"x".repeat(9000)}}}));
    let mut needs = needs.remove(0);
    needs.title = "t".repeat(6000);
    manager.broadcast(needs, "").await.unwrap();
    manager.observe(&json!({"sessionId":"w","ambientState":"idle"}));
    let mut landed = test_event();
    landed.kind = Kind::Finished;
    landed.session = "w".into();
    landed.ran_for = 3_600_000;
    manager.broadcast(landed, "").await.unwrap();
    let seen = service.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let (first, second) = (&seen[0], &seen[1]);
    assert_eq!(first.headers["ttl"], "21600");
    assert_eq!(first.headers["urgency"], "high");
    assert!(first.headers.get("topic").is_none());
    assert_eq!(first.headers["content-encoding"], "aes128gcm");
    // 3072 bytes of plaintext plus the aes128gcm header and tag.
    assert!(
        first.body <= delivery::MAX_PAYLOAD + 86 + 17,
        "{}",
        first.body
    );
    assert_eq!(second.headers["ttl"], "3600");
    assert_eq!(second.headers["urgency"], "normal");
    assert_eq!(
        second.headers["topic"].to_str().unwrap(),
        delivery::topic(Kind::Finished, "w").unwrap()
    );
    let authorization = first.headers["authorization"].to_str().unwrap();
    let jwt = authorization
        .strip_prefix("vapid t=")
        .unwrap()
        .split(',')
        .next()
        .unwrap();
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let claims: Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(jwt.split('.').nth(1).unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(claims["aud"], "https://push.example:8443");
    assert!(claims.get("iat").is_none() && claims.get("nbf").is_none());
    assert!(authorization.contains(&format!("k={}", manager.keys.public_key)));
}

#[tokio::test]
async fn a_needs_you_retry_is_dropped_once_the_session_moved_on() {
    let service = Service::default();
    let policy = Policy {
        waits: vec![Duration::from_millis(300); 3],
        timeout: Duration::from_millis(500),
        max_retry_after: Duration::from_secs(120),
    };
    let (_root, manager) = manager(&service, policy).await;
    service.answer(
        "/phone",
        &[Answer::Status(503, None), Answer::Status(201, None)],
    );
    manager
        .subscribe(caller(), row("https://push.example/phone"))
        .await
        .unwrap();
    let blocked = json!({"sessionId":"w","ambientState":"waiting_approval","pendingRequestId":"r1",
        "pendingApproval":{"toolName":"Bash","toolInput":{"command":"ls"}}});
    let needs = manager.observe(&blocked).remove(0);
    let running = {
        let manager = manager.clone();
        tokio::spawn(async move { manager.broadcast(needs, "").await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(service.hits("/phone").len(), 1);
    // The person approved on the desktop and the agent finished: the queued
    // retry must not put a stale "needs you" over the "landed".
    let landed = manager.observe(&json!({"sessionId":"w","ambientState":"idle"}));
    assert_eq!(landed[0].kind, Kind::Finished);
    let reply = running.await.unwrap().unwrap();
    assert_eq!(reply["superseded"], 1);
    assert_eq!(reply["delivered"], 0);
    assert_eq!(service.hits("/phone").len(), 1);
    // Still blocked on the same request: the retry goes out.
    service.answer(
        "/phone",
        &[Answer::Status(503, None), Answer::Status(201, None)],
    );
    let needs = manager.observe(&blocked).remove(0);
    let reply = manager.broadcast(needs, "").await.unwrap();
    assert_eq!(reply["delivered"], 1);
    assert_eq!(service.hits("/phone").len(), 3);
}

#[tokio::test]
async fn push_test_scoped_to_one_device_reports_why_and_unscoped_reports_counts() {
    let service = Service::default();
    let (_root, manager) = manager(&service, quick()).await;
    service.answer("/mine", &[Answer::Status(403, None)]);
    manager
        .subscribe(caller(), row("https://push.example/mine"))
        .await
        .unwrap();
    manager
        .subscribe(caller(), row("https://push.example/other"))
        .await
        .unwrap();
    let scoped = manager
        .test(&caller(), Some("https://push.example/mine".into()))
        .await
        .unwrap();
    assert_eq!(scoped["devices"], 1);
    assert_eq!(scoped["results"][0]["service"], "push.example");
    assert_eq!(scoped["results"][0]["delivered"], false);
    assert_eq!(scoped["results"][0]["status"], 403);
    assert!(
        scoped["results"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("VAPID")
    );
    let all = manager.test(&caller(), None).await.unwrap();
    assert_eq!(all["devices"], 2);
    assert_eq!(all["delivered"], 1);
    assert!(all.get("results").is_none());
    // The broadcast pool being full does not refuse a test.
    let held: Vec<_> = (0..64)
        .map(|_| manager.broadcasts.clone().try_acquire_owned().unwrap())
        .collect();
    assert!(manager.broadcast(test_event(), "").await.is_err());
    assert_eq!(manager.test(&caller(), None).await.unwrap()["devices"], 2);
    drop(held);
}

#[tokio::test]
async fn push_test_by_endpoint_refuses_other_pairings_and_empty_credentials() {
    let service = Service::default();
    let (_root, manager) = manager(&service, quick()).await;
    let mut other = caller();
    other.token_id = "another-pairing".into();
    let mut anonymous = caller();
    anonymous.token_id = String::new();
    let mut host = caller();
    host.authenticated_host = true;
    host.scope = "operator".into();
    host.token_id = "host-fingerprint".into();
    manager
        .subscribe(caller(), row("https://push.example/mine"))
        .await
        .unwrap();
    manager
        .subscribe(other.clone(), row("https://push.example/theirs"))
        .await
        .unwrap();
    // A row stored without a credential is reachable by no non-host caller,
    // not even one that has none either.
    manager
        .subscribe(anonymous.clone(), row("https://push.example/unowned"))
        .await
        .unwrap();
    for (who, path) in [
        (&other, "/mine"),
        (&caller(), "/theirs"),
        (&anonymous, "/mine"),
        (&anonymous, "/theirs"),
        (&anonymous, "/unowned"),
    ] {
        let refused = manager
            .test(who, Some(format!("https://push.example{path}")))
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("not subscribed"), "{path}");
    }
    assert!(service.seen.lock().unwrap().is_empty());
    // A pairing reaches its own row; the host reaches any row.
    let own = manager
        .test(&other, Some("https://push.example/theirs".into()))
        .await
        .unwrap();
    assert_eq!(own["results"][0]["delivered"], true);
    let any = manager
        .test(&host, Some("https://push.example/unowned".into()))
        .await
        .unwrap();
    assert_eq!(any["results"][0]["delivered"], true);
    assert_eq!(service.hits("/theirs").len(), 1);
    assert_eq!(service.hits("/unowned").len(), 1);
    assert_eq!(service.hits("/mine").len(), 0);
    // Rows the host subscribed are marked, so the owner can tell them apart.
    manager
        .subscribe(host, row("https://push.example/desk"))
        .await
        .unwrap();
    assert_eq!(
        listed(&manager, "https://push.example/desk").unwrap()["host"],
        true
    );
    assert_eq!(
        listed(&manager, "https://push.example/mine").unwrap()["host"],
        false
    );
}
