use super::*;
use std::sync::atomic::AtomicUsize;

struct Fixture {
    sampler: Arc<UsageSampler>,
    daemon: Arc<super::fixture::HttpDaemon>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Semaphore>,
    reads: Arc<AtomicUsize>,
    stop: tokio::sync::oneshot::Sender<()>,
    server: tokio::task::JoinHandle<()>,
}
async fn fixture() -> Fixture {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let reads = Arc::new(AtomicUsize::new(0));
    let (notice, gate, count) = (entered.clone(), release.clone(), reads.clone());
    let app = axum::Router::new().route(
        "/usage/report",
        axum::routing::get(move || {
            let (notice, gate, count) = (notice.clone(), gate.clone(), count.clone());
            async move {
                let sample = count.fetch_add(1, Ordering::SeqCst) + 1;
                notice.notify_one();
                gate.acquire().await.unwrap().forget();
                axum::Json(json!({"providers":[],"fixtureSample":sample}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daemon =
        super::fixture::HttpDaemon::new(&format!("http://{}", listener.local_addr().unwrap()));
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });
    let sampler = UsageSampler::new(Some(Daemon::Fixture(daemon.clone())));
    Fixture {
        sampler: Arc::new(sampler),
        daemon,
        entered,
        release,
        reads,
        stop,
        server,
    }
}
async fn cache_published(sampler: &UsageSampler) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if sampler.cache.lock().unwrap().report.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("owned fetch did not publish after all waiters left");
}
async fn finish(f: Fixture) {
    f.daemon.close();
    f.stop.send(()).unwrap();
    f.server.await.unwrap();
}
#[tokio::test]
async fn cancelled_last_waiter_does_not_cancel_fetch_or_lose_late_cache_publication() {
    let f = fixture().await;
    let sampler = f.sampler.clone();
    let waiter = tokio::spawn(async move { sampler.report(Duration::ZERO).await });
    tokio::time::timeout(Duration::from_secs(3), f.entered.notified())
        .await
        .expect("upstream request was not entered");
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    f.release.add_permits(1);
    cache_published(&f.sampler).await;
    assert_eq!(
        f.sampler.report(Duration::from_secs(60)).await.unwrap()["fixtureSample"],
        1
    );
    assert_eq!(
        f.reads.load(Ordering::SeqCst),
        1,
        "late observation must not need a second fetch"
    );
    finish(f).await;
}
#[tokio::test]
async fn caller_three_second_budget_does_not_end_the_ten_second_shared_fetch() {
    assert_eq!(CALLER_WAIT, Duration::from_secs(3));
    assert_eq!(FETCH_TIMEOUT, Duration::from_secs(10));
    let f = fixture().await;
    let sampler = f.sampler.clone();
    let waiter = tokio::spawn(async move { sampler.report(Duration::ZERO).await });
    tokio::time::timeout(Duration::from_secs(3), f.entered.notified())
        .await
        .expect("upstream request was not entered");
    let error = waiter.await.unwrap().unwrap_err().to_string();
    assert!(error.contains("caller budget"), "{error}");
    assert!(
        f.sampler.cache.lock().unwrap().flight.is_some(),
        "caller timeout killed the shared flight"
    );
    assert!(f.sampler.cache.lock().unwrap().report.is_none());
    f.release.add_permits(1);
    cache_published(&f.sampler).await;
    assert_eq!(
        f.sampler.report(Duration::from_secs(60)).await.unwrap()["fixtureSample"],
        1
    );
    assert_eq!(f.reads.load(Ordering::SeqCst), 1);
    finish(f).await;
}
#[tokio::test]
async fn a_spawn_waits_briefly_then_uses_the_last_reading_or_routes_without_one() {
    let wait = Duration::from_millis(200);
    let f = fixture().await;
    // No reading yet: the spawn routes on unknown capacity, and says so,
    // well before the fetch deadline.
    let dir = tempfile::tempdir().unwrap();
    let routing = RoutingService::open(dir.path().into()).unwrap();
    let _ = routing.sampler.set(f.sampler.clone());
    let started = Instant::now();
    let decision = routing
        .auto_select_within(
            json!({"role":"implementer"}),
            json!({"claude":true,"codex":true}),
            wait,
        )
        .await;
    assert!(started.elapsed() < Duration::from_secs(2), "spawn held");
    assert_eq!(decision["eligible"], true, "{decision}");
    assert!(
        decision["reason"]
            .to_string()
            .contains("did not arrive within 200 ms; capacity remains unknown"),
        "{decision}"
    );
    // The shared fetch was left open and fills the cache for later readers.
    f.release.add_permits(1);
    cache_published(&f.sampler).await;
    // A fetch that hangs past the wait gives way to the last reading.
    let (report, why) = f.sampler.report_for_spawn(Duration::ZERO, wait).await;
    assert_eq!(report.unwrap()["fixtureSample"], 1);
    assert!(
        why.as_deref()
            .is_some_and(|why| why.contains("using the last usage reading")),
        "{why:?}"
    );
    // A fresh enough reading answers at once, with nothing to explain.
    let (report, why) = f
        .sampler
        .report_for_spawn(Duration::from_secs(60), wait)
        .await;
    assert!(report.is_some() && why.is_none());
    // A reading older than the spawn limit is no reading: the spawn routes on
    // unknown capacity rather than on a window that may long since have moved.
    {
        let mut cache = f.sampler.cache.lock().unwrap();
        let (at, _) = cache.report.as_mut().unwrap();
        *at = Instant::now()
            .checked_sub(super::SPAWN_READING_LIMIT + Duration::from_secs(60))
            .expect("a monotonic clock older than six minutes");
    }
    let (report, why) = f.sampler.report_for_spawn(Duration::ZERO, wait).await;
    assert!(report.is_none(), "{report:?}");
    assert!(
        why.as_deref()
            .is_some_and(|why| why.contains("too old to route on")
                && why.ends_with("capacity remains unknown")),
        "{why:?}"
    );
    let decision = routing
        .auto_select_within(
            json!({"role":"implementer"}),
            json!({"claude":true,"codex":true}),
            wait,
        )
        .await;
    assert_eq!(decision["eligible"], true, "{decision}");
    assert!(
        decision["reason"]
            .to_string()
            .contains("too old to route on"),
        "{decision}"
    );
    f.release.add_permits(1);
    finish(f).await;
}
