use super::*;
use claudemon::daemon::embedded::{Command, EmbeddedClient};
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
type Fetch = Shared<BoxFuture<'static, std::result::Result<Value, String>>>;
const CALLER_WAIT: Duration = Duration::from_secs(3);
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// The oldest cached reading a spawn routes on when its fresh fetch is late.
/// The poller idles for 15 minutes after its last use, and neither capacity
/// nor pacing ages a report, so anything older counts as no reading.
pub(crate) const SPAWN_READING_LIMIT: Duration = Duration::from_secs(5 * 60);
/// A refresh waits on one CLI probe per account (20 s ceiling each, run side by side).
const REFRESH_TIMEOUT: Duration = Duration::from_secs(29);
struct Flight {
    generation: u64,
    result: Fetch,
    cancel: tokio::task::AbortHandle,
}

#[cfg(test)]
mod catalog_tests;
#[cfg(test)]
mod fixture;
#[cfg(test)]
mod flight_tests;
#[cfg(test)]
mod preview_tests;
#[cfg(test)]
mod report_tests;
/// Where the sampler reads usage reports and provider model catalogs: the
/// engine this hub embeds. Tests stand an HTTP fixture daemon in its place.
#[derive(Clone)]
pub(crate) enum Daemon {
    Engine(EmbeddedClient),
    #[cfg(test)]
    Fixture(Arc<fixture::HttpDaemon>),
}
impl Daemon {
    async fn request(&self, method: &str, path: &str, payload: Option<Value>) -> Result<Value> {
        match self {
            Self::Engine(engine) => {
                engine
                    .request(Command::Request {
                        method: method.into(),
                        path: path.into(),
                        payload,
                    })
                    .await
            }
            #[cfg(test)]
            Self::Fixture(daemon) => daemon.request(method, path, payload).await,
        }
    }
}

fn claude_models(catalog: &Value) -> Option<Vec<Value>> {
    #[derive(serde::Deserialize)]
    struct Alias {
        value: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct Catalog {
        aliases: Option<Vec<Option<Alias>>>,
        seen: Option<Vec<Option<String>>>,
    }
    let catalog: Catalog = serde_json::from_value(catalog.clone()).ok()?;
    let ids = catalog
        .aliases
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|a| a.value)
        .chain(catalog.seen.into_iter().flatten().flatten());
    let models: Vec<_> = ids
        .filter(|id| !id.is_empty())
        .map(|id| json!({"id":id}))
        .collect();
    (!models.is_empty()).then_some(models)
}

fn provider_models(catalog: &Value) -> Option<Vec<Value>> {
    #[derive(serde::Deserialize)]
    struct Model {
        id: Option<String>,
        #[serde(rename = "effortLevels")]
        effort_levels: Option<Vec<Option<String>>>,
    }
    // Missing/malformed envelopes are unknown, not a successful zero-model
    // answer. A present null/empty models list retains the Go empty-list rule.
    let rows: Option<Vec<Option<Model>>> =
        serde_json::from_value(catalog.get("models")?.clone()).ok()?;
    Some(
        rows.into_iter()
            .flatten()
            .flatten()
            .filter_map(|row| {
                let id = row.id.filter(|id| !id.is_empty())?;
                let mut model = json!({"id":id});
                let levels: Vec<_> = row
                    .effort_levels
                    .into_iter()
                    .flatten()
                    .map(|level| level.unwrap_or_default())
                    .collect();
                if !levels.is_empty() {
                    model["effortLevels"] = json!(levels);
                }
                Some(model)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    #[tokio::test]
    async fn daemon_usage_joins_inflight_but_decisions_do_not_reuse_completed_cache() {
        let reads = Arc::new(AtomicUsize::new(0));
        let count = reads.clone();
        let app = axum::Router::new().route(
            "/usage/report",
            axum::routing::get(move || {
                let count = count.clone();
                async move {
                    let sample = count.fetch_add(1, Ordering::SeqCst) + 1;
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    axum::Json(json!({"providers":[],"fixtureSample":sample}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let daemon =
            fixture::HttpDaemon::new(&format!("http://{}", listener.local_addr().unwrap()));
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
        let (a, b) = tokio::join!(
            sampler.report(Duration::ZERO),
            sampler.report(Duration::ZERO)
        );
        assert_eq!(a.unwrap()["fixtureSample"], 1);
        assert_eq!(b.unwrap()["fixtureSample"], 1);
        assert_eq!(
            sampler.report(Duration::from_secs(60)).await.unwrap()["fixtureSample"],
            1
        );
        assert_eq!(
            sampler.report(Duration::ZERO).await.unwrap()["fixtureSample"],
            2
        );
        daemon.close();
        assert!(sampler.report(Duration::ZERO).await.is_err());
        assert!(sampler.cache.lock().unwrap().report.is_none());
        assert!(
            sampler.report(Duration::from_secs(60)).await.is_err(),
            "a known failed refresh must not turn an old observation back into success"
        );
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        stop.send(()).unwrap();
        server.await.unwrap();
    }
    #[test]
    fn provider_catalog_requires_typed_launchable_ids_without_exposing_extra_fields() {
        assert_eq!(
            provider_models(&json!({"models":[null,{}, {"id":null}, {"id":""}]})),
            Some(vec![])
        );
        assert_eq!(provider_models(&json!({"models":null})), Some(vec![]));
        assert_eq!(
            provider_models(
                &json!({"models":[{"id":"model","effortLevels":[null,"high"],"private":"do-not-project"}]})
            ),
            Some(vec![json!({"id":"model","effortLevels":["","high"]})])
        );
        for invalid in [
            Value::Null,
            json!({}),
            json!({"models":{}}),
            json!({"models":[{"id":42}]}),
            json!({"models":[{"id":"valid"},{"id":"bad","effortLevels":[42]}]}),
        ] {
            assert!(provider_models(&invalid).is_none(), "{invalid}");
        }
    }
    #[test]
    fn actual_claude_aliases_and_seen_form_catalog_but_empty_is_unknown() {
        assert_eq!(
            claude_models(
                &json!({"aliases":[{"value":"sonnet"},{"value":""}],"seen":["claude-fixture"]})
            ),
            Some(vec![json!({"id":"sonnet"}), json!({"id":"claude-fixture"})])
        );
        assert!(claude_models(&json!({"aliases":[],"seen":[]})).is_none());
        assert!(claude_models(&Value::Null).is_none());
        assert!(claude_models(&json!({"aliases":[{"value":"sonnet"}],"seen":[42]})).is_none());
    }
}
#[derive(Default)]
struct Cache {
    report: Option<(Instant, Value)>,
    flight: Option<Flight>,
    generation: u64,
}
/// Host-owned report transport. Concurrent callers join the same fetch; decisions
/// never consume a completed cache entry. Overview may reuse one for one minute.
pub struct UsageSampler {
    daemon: Option<Daemon>,
    hub: Option<crate::Handle>,
    cache: Arc<Mutex<Cache>>,
    catalog_flight: AtomicBool,
    catalog_last: Mutex<Option<Instant>>,
}
impl Drop for UsageSampler {
    fn drop(&mut self) {
        // Cancel the outstanding read when its sampler owner drops. Dropping
        // one waiter does not reach this while the service still owns it.
        if let Ok(mut cache) = self.cache.lock()
            && let Some(flight) = cache.flight.take()
        {
            flight.cancel.abort();
        }
    }
}

impl UsageSampler {
    pub(crate) fn new(daemon: Option<Daemon>) -> Self {
        Self {
            daemon,
            hub: None,
            cache: Arc::new(Mutex::new(Cache::default())),
            catalog_flight: AtomicBool::new(false),
            catalog_last: Mutex::new(None),
        }
    }
    fn refresh_catalog(self: &Arc<Self>, service: Arc<RoutingService>) {
        let mut last = self.catalog_last.lock().unwrap();
        if last.is_some_and(|at| at.elapsed() < Duration::from_secs(5)) {
            return;
        }
        if self.catalog_flight.swap(true, Ordering::AcqRel) {
            return;
        }
        *last = Some(Instant::now());
        drop(last);
        let sampler = self.clone();
        tokio::spawn(async move {
            struct Reset(Arc<UsageSampler>);
            impl Drop for Reset {
                fn drop(&mut self) {
                    self.0.catalog_flight.store(false, Ordering::Release);
                }
            }
            let _reset = Reset(sampler.clone());
            let matrix = service.matrix();
            let mut providers = std::collections::BTreeSet::new();
            for rows in matrix["profiles"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.values())
            {
                for row in rows.as_object().into_iter().flat_map(|m| m.values()) {
                    for a in candidates(row) {
                        providers.insert(word(&a["provider"]).to_string());
                    }
                }
            }
            let cached = service.catalog();
            let requests = providers
                .into_iter()
                .filter(|p| {
                    cached[p]["state"] != "available"
                        || cached[p]["observedAt"]
                            .as_i64()
                            .is_none_or(|at| chrono::Utc::now().timestamp_millis() - at >= 600_000)
                })
                .map(|p| {
                    let daemon = sampler.daemon.clone();
                    let hub = sampler.hub.clone();
                    let service = service.clone();
                    async move {
                        if p == "claude" {
                            // Ask the actual model owner after startup: a hub-only
                            // control plane leaves this method to its upstream worker.
                            // An empty response is unknown.
                            let result = async {
                                let hub = hub.ok_or_else(|| {
                                    anyhow::anyhow!("model catalog bus unavailable")
                                })?;
                                let client = crate::client::Client::connect_service(&hub).await?;
                                let result = client
                                    .call_with_timeout(
                                        "launch.models",
                                        json!({}),
                                        Duration::from_secs(20),
                                    )
                                    .await;
                                client.close();
                                result
                            }
                            .await;
                            service
                                .update_catalog(&p, result.ok().as_ref().and_then(claude_models));
                            return;
                        }
                        if !["codex", "antigravity", "copilot", "opencode", "pi"]
                            .contains(&p.as_str())
                        {
                            return;
                        }
                        let result = tokio::time::timeout(Duration::from_secs(20), async {
                            match daemon {
                                Some(daemon) => {
                                    daemon
                                        .request("GET", &format!("/providers/{p}/models"), None)
                                        .await
                                }
                                None => bail!("model catalog has no daemon"),
                            }
                        })
                        .await;
                        let models = result
                            .ok()
                            .and_then(Result::ok)
                            .and_then(|value| provider_models(&value));
                        service.update_catalog(&p, models);
                    }
                });
            futures_util::future::join_all(requests).await;
        });
    }
    /// Have the daemon re-read every account NOW and adopt its answer as the
    /// current observation, so the next `usage.report` serves it too. Unlike
    /// [`Self::report`] this waits for the daemon: a person asked for it.
    pub async fn refresh(&self) -> Result<Value> {
        let report = tokio::time::timeout(REFRESH_TIMEOUT, async {
            match &self.daemon {
                Some(daemon) => {
                    daemon
                        .request("POST", "/usage/refresh", Some(json!({})))
                        .await
                }
                None => bail!("usage sampler has no daemon"),
            }
        })
        .await
        .map_err(|_| anyhow::anyhow!("usage refresh deadline exceeded"))??;
        if !report["providers"].is_array() {
            bail!("invalid usage report: providers absent");
        }
        let mut cache = self.cache.lock().unwrap();
        // A read that started before this one must not overwrite it when it lands.
        cache.generation += 1;
        cache.flight = None;
        cache.report = Some((Instant::now(), report.clone()));
        Ok(report)
    }
    pub async fn report(&self, max_age: Duration) -> Result<Value> {
        let future = {
            let mut cache = self.cache.lock().unwrap();
            if !max_age.is_zero()
                && let Some((at, report)) = &cache.report
                && at.elapsed() < max_age
            {
                return Ok(report.clone());
            }
            if let Some(flight) = &cache.flight {
                flight.result.clone()
            } else {
                let daemon = self.daemon.clone();
                let saved = self.cache.clone();
                cache.generation += 1;
                let generation = cache.generation;
                let (send, receive) =
                    tokio::sync::oneshot::channel::<std::result::Result<Value, String>>();
                let future = async move {
                    receive.await.unwrap_or_else(|_| {
                        Err("usage sampler stopped before fetch completed".into())
                    })
                }
                .boxed()
                .shared();
                // The sampler owns the read independently of any caller. A
                // cancelled/expired waiter must not discard a late observation.
                let task = tokio::spawn(async move {
                    let fetched = tokio::time::timeout(FETCH_TIMEOUT, async {
                        let report = match daemon {
                            Some(daemon) => daemon.request("GET", "/usage/report", None).await?,
                            None => bail!("usage sampler has no daemon"),
                        };
                        if !report["providers"].is_array() {
                            bail!("invalid usage report: providers absent");
                        }
                        Ok::<_, anyhow::Error>(report)
                    })
                    .await;
                    let result = match fetched {
                        Ok(result) => result.map_err(|error| error.to_string()),
                        Err(_) => Err("usage sampler fetch deadline exceeded".into()),
                    };
                    {
                        let mut cache = saved.lock().unwrap();
                        if cache
                            .flight
                            .as_ref()
                            .is_some_and(|flight| flight.generation == generation)
                        {
                            cache.flight = None;
                            cache.report = result
                                .as_ref()
                                .ok()
                                .map(|report| (Instant::now(), report.clone()));
                        }
                    }
                    // Publish cache first: even with no remaining waiter, the
                    // next Overview request can use this bounded observation.
                    let _ = send.send(result);
                });
                cache.flight = Some(Flight {
                    generation,
                    result: future.clone(),
                    cancel: task.abort_handle(),
                });
                future
            }
        };
        tokio::time::timeout(CALLER_WAIT, future).await
            .map_err(|_| anyhow::anyhow!("usage report did not arrive within the 3-second caller budget; shared fetch remains open for a later reader"))?
            .map_err(anyhow::Error::msg)
    }
    /// A spawn's reading: [`Self::report`] if it answers within `wait`, else
    /// the last reading this sampler holds if it is younger than
    /// [`SPAWN_READING_LIMIT`]. The second value says why the reading is not a
    /// fresh one; `None` for the report means there is no usable reading and
    /// capacity is unknown (the matrix's `when_unknown` assumption, as for
    /// `routing.select` when its fetch fails). A spawn never waits out the
    /// full fetch deadline: the shared fetch stays open and fills the cache
    /// for the next reader.
    pub(crate) async fn report_for_spawn(
        &self,
        max_age: Duration,
        wait: Duration,
    ) -> (Option<Value>, Option<String>) {
        let why = match tokio::time::timeout(wait, self.report(max_age)).await {
            Ok(Ok(report)) => return (Some(report), None),
            Ok(Err(error)) => format!("usage unavailable: {error}"),
            Err(_) => format!("usage report did not arrive within {} ms", wait.as_millis()),
        };
        let cached = self.cache.lock().unwrap().report.clone();
        match cached {
            Some((at, report)) if at.elapsed() < SPAWN_READING_LIMIT => (
                Some(report),
                Some(format!(
                    "{why}; using the last usage reading, {} s old",
                    at.elapsed().as_secs()
                )),
            ),
            Some((at, _)) => (
                None,
                Some(format!(
                    "{why}; the last usage reading is {} s old, too old to route on; capacity remains unknown",
                    at.elapsed().as_secs()
                )),
            ),
            None => (None, Some(format!("{why}; capacity remains unknown"))),
        }
    }
}
pub(crate) fn install(
    registrar: &mut crate::Registrar,
    routing: Arc<RoutingService>,
    daemon: Option<Daemon>,
    hub: crate::Handle,
) {
    let mut sampler = UsageSampler::new(daemon);
    sampler.hub = Some(hub.clone());
    let sampler = Arc::new(sampler);
    // Spawn-time selection (`auto_select`) reads the same bounded observations.
    let _ = routing.sampler.set(sampler.clone());
    for method in [
        "routing.select",
        "routing.preview",
        "usage.report",
        "usage.refresh",
        "routing.preferences.get",
        "routing.preferences.validate",
        "routing.preferences.save",
        "routing.preferences.reset",
    ] {
        let service = routing.clone();
        let sampler = sampler.clone();
        let publisher = hub.clone();
        registrar.handler(method, move |caller, params| {
            let service = service.clone();
            let sampler = sampler.clone();
            let publisher = publisher.clone();
            async move {
                if method.starts_with("routing.preferences.") {
                    return tokio::task::spawn_blocking(move || {
                        service.preferences(&caller, method, params)
                    })
                    .await?;
                }
                if method == "usage.refresh" {
                    if !params.is_null() && params != json!({}) {
                        bail!("usage.refresh: no parameters accepted");
                    }
                    let report = sampler
                        .refresh()
                        .await
                        .context("usage.refresh unavailable")?;
                    return Ok(service.usage_report(&report, chrono::Utc::now().timestamp()));
                }
                if method == "usage.report" {
                    if !params.is_null() && params != json!({}) {
                        bail!("usage.report: no parameters accepted");
                    }
                    let report = sampler
                        .report(Duration::from_secs(60))
                        .await
                        .context("usage.report unavailable")?;
                    return Ok(service.usage_report(&report, chrono::Utc::now().timestamp()));
                }
                if method == "routing.preview" {
                    super::preview::validate_request(&params)?;
                }
                if method == "routing.select" {
                    sampler.refresh_catalog(service.clone());
                }
                let report = sampler
                    .report(Duration::ZERO)
                    .await;
                let (report, warning) = match report {
                    Ok(v) => (v, None),
                    Err(e) => (
                        json!({"providers":[]}),
                        Some(format!("usage unavailable: {e}; capacity remains unknown")),
                    ),
                };
                let instant = chrono::Utc::now();
                let now = instant.timestamp();
                let usage_known = warning.is_none();
                let mut decision = if method == "routing.preview" {
                    select(&service.decision_matrix(), &params, &report, now)
                        .map_err(|_| anyhow::anyhow!("routing preview unavailable; inspect host routing policy"))?
                } else {
                    service.select(params, &report, now)?
                };
                if let Some(warning) = warning {
                    decision["reason"]
                        .as_array_mut()
                        .unwrap()
                        .push(warning.into());
                }
                if method == "routing.preview" {
                    return Ok(super::preview::project(&decision, instant.timestamp_millis(), usage_known));
                }
                if method == "routing.select" {
                    if service.catalog_pending() {
                        decision["reason"].as_array_mut().unwrap().push(json!("the routing service still owes routing.yaml a catalog check (either none has run yet, or a provider named in it could not answer the last one)"));
                    }
                    service.log_decision(&decision);
                    // Failure to deliver during shutdown cannot invalidate an
                    // already recorded decision, matching the reference sink.
                    let _ = publisher
                        .publish_wait(crate::protocol::Event::new(
                            "routing.decision",
                            "routing",
                            super::events::projection(&decision),
                        ))
                        .await;
                }
                Ok(decision)
            }
        });
    }
}
