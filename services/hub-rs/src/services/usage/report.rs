//! Subscription usage: the engine's `GET /usage/report`, read through one
//! shared, bounded fetch, and served as `usage.report` / `usage.refresh` with
//! each window's pace (see [`super::limits`]).
use super::limits;
use crate::services::accounts::profiles::{Profile, Profiles, config_root};
use anyhow::{Context, Result, bail};
use claudemon::{
    daemon::embedded::{Command, EmbeddedClient},
    session::account_usage::normalize_root,
};
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
type Fetch = Shared<BoxFuture<'static, std::result::Result<Value, String>>>;
const CALLER_WAIT: Duration = Duration::from_secs(3);
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// A refresh waits on one CLI probe per account (20 s ceiling each, run side by side).
const REFRESH_TIMEOUT: Duration = Duration::from_secs(29);
struct Flight {
    generation: u64,
    result: Fetch,
    cancel: tokio::task::AbortHandle,
}

#[cfg(test)]
mod fixture;
#[cfg(test)]
mod flight_tests;
/// Where the sampler reads usage reports: the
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

#[derive(Default)]
struct Cache {
    report: Option<(Instant, Value)>,
    flight: Option<Flight>,
    generation: u64,
}
/// Host-owned report transport. Concurrent callers join the same fetch;
/// `usage.report` may reuse a completed one for one minute.
pub struct UsageSampler {
    daemon: Option<Daemon>,
    cache: Arc<Mutex<Cache>>,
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
            cache: Arc::new(Mutex::new(Cache::default())),
        }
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
}

/// Name on each Claude account the launch profiles that sign in to it
/// (`profiles: [{id, name}]`), so a client can offer an account and launch on it without
/// comparing folder spellings.
fn name_profiles(report: &mut Value, profiles: &[Profile], home: &Path) {
    let roots: Vec<(String, Value)> = profiles
        .iter()
        .filter(|profile| profile.serves("claude"))
        .map(|profile| {
            let root = config_root(profile, home).unwrap_or_default();
            let named = json!({"id": profile.id, "name": profile.name});
            (normalize_root(&root.to_string_lossy()), named)
        })
        .collect();
    for provider in report["providers"].as_array_mut().into_iter().flatten() {
        if provider["provider"] != "claude" {
            continue;
        }
        for account in provider["accounts"].as_array_mut().into_iter().flatten() {
            let Some(root) = account["account"].as_str().map(str::to_owned) else {
                continue;
            };
            // As folders: Windows writes one with either slash.
            let own = roots
                .iter()
                .filter(|(own, _)| Path::new(own) == Path::new(&root));
            account["profiles"] = own.map(|(_, profile)| profile.clone()).collect();
        }
    }
}

/// Registers `usage.report` (a reading up to a minute old) and
/// `usage.refresh` (the engine re-reads every account now).
pub(crate) fn install(
    registrar: &mut crate::Registrar,
    daemon: Option<Daemon>,
    profiles: Option<(Profiles, PathBuf)>,
) {
    let sampler = Arc::new(UsageSampler::new(daemon));
    let profiles = Arc::new(profiles);
    for method in ["usage.report", "usage.refresh"] {
        let (sampler, profiles) = (sampler.clone(), profiles.clone());
        registrar.handler(method, move |_caller, params| {
            let (sampler, profiles) = (sampler.clone(), profiles.clone());
            async move {
                if !params.is_null() && params != json!({}) {
                    bail!("{method}: no parameters accepted");
                }
                let report = if method == "usage.refresh" {
                    sampler
                        .refresh()
                        .await
                        .context("usage.refresh unavailable")?
                } else {
                    sampler
                        .report(Duration::from_secs(60))
                        .await
                        .context("usage.report unavailable")?
                };
                let mut report =
                    limits::projection(&report, &limits::pacing(), chrono::Utc::now().timestamp());
                tokio::task::spawn_blocking(move || {
                    if let Some((profiles, home)) = &*profiles {
                        name_profiles(&mut report, &profiles.list(), home);
                    }
                    report
                })
                .await
                .context("launch profiles could not be read")
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_claude_account_names_the_profiles_that_sign_in_to_it() {
        let profile = |id: &str, dir: &str, provider: &str| Profile {
            id: id.into(),
            name: id.to_uppercase(),
            config_dir: dir.into(),
            provider: provider.into(),
            ..Default::default()
        };
        let profiles = [
            profile("default", "", ""),
            profile("work", "~/.claude-work", ""),
            profile("again", "/home/u/.claude-work/", ""),
            profile("cx", "", "codex"),
        ];
        let account = |root: Value| json!({"account":root});
        let mut report = json!({"providers":[
            {"provider":"claude","accounts":[account(json!("")),
                account(json!("/home/u/.claude-work")),account(json!("/elsewhere")),account(Value::Null)]},
            {"provider":"codex","accounts":[account(json!(""))]}]});
        name_profiles(&mut report, &profiles, Path::new("/home/u"));
        let ids = |at: &str| report.pointer(at).cloned();
        let claude = |ix: usize| ids(&format!("/providers/0/accounts/{ix}/profiles"));
        let named = |id: &str| json!({"id":id,"name":id.to_uppercase()});
        assert_eq!(claude(0), Some(json!([named("default")])));
        assert_eq!(claude(1), Some(json!([named("work"), named("again")])));
        assert_eq!(claude(2), Some(json!([])));
        assert_eq!(claude(3), None, "whose account it is, is not known");
        assert_eq!(ids("/providers/1/accounts/0/profiles"), None);
    }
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
}
