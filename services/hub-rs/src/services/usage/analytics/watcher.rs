use super::*;
use crate::services::launch::agent_lifecycle::Lifecycle;
use claudemon::daemon::embedded::{Command, EmbeddedClient};
use std::time::Duration;
pub struct Watcher {
    service: Arc<Analytics>,
    engine: Option<EmbeddedClient>,
    profiles: Arc<crate::services::accounts::profiles::Profiles>,
    home: PathBuf,
    cancelled: tokio::sync::watch::Sender<bool>,
    /// Host metadata for each session row (launch, replacement lineage).
    enrichers: crate::services::sessions::snapshots::SnapshotEnrichers,
    /// Which sessions continue a copy of an outside conversation.
    lifecycle: Option<Arc<Lifecycle>>,
}
impl Watcher {
    pub fn new(
        service: Arc<Analytics>,
        engine: Option<EmbeddedClient>,
        profiles: Arc<crate::services::accounts::profiles::Profiles>,
        home: PathBuf,
    ) -> Arc<Self> {
        let (cancelled, _) = tokio::sync::watch::channel(false);
        Arc::new(Self {
            service,
            engine,
            profiles,
            home,
            cancelled,
            enrichers: Default::default(),
            lifecycle: None,
        })
    }
    pub fn close(&self) {
        self.cancelled.send_replace(true);
    }
    fn roots(&self) -> Vec<PathBuf> {
        let default = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.home.join(".claude"));
        let mut roots = vec![default.join("projects")];
        for p in self
            .profiles
            .list()
            .into_iter()
            .filter(|p| p.provider.is_empty() || p.provider == "claude")
        {
            if !p.config_dir.is_empty() {
                let root = if p.config_dir == "~" {
                    self.home.clone()
                } else if let Some(rest) = p.config_dir.strip_prefix("~/") {
                    self.home.join(rest)
                } else {
                    PathBuf::from(p.config_dir)
                };
                roots.push(root.join("projects"));
            }
        }
        roots
    }
    /// Record every session the engine knows into the analytics store, then
    /// answer `method` from it.
    pub async fn query(self: &Arc<Self>, method: &'static str, params: Value) -> Result<Value> {
        self.timed(method, params, Pass::Query).await
    }
    /// Every pass is logged by its cost: a slow one is one the disk feels.
    async fn timed(
        self: &Arc<Self>,
        method: &'static str,
        params: Value,
        pass: Pass,
    ) -> Result<Value> {
        let started = std::time::Instant::now();
        let sessions = std::sync::atomic::AtomicUsize::new(0);
        let result = self.observe(method, params, &sessions, pass).await;
        let took = started.elapsed();
        let sessions = sessions.into_inner();
        if took >= Duration::from_secs(1) {
            tracing::warn!(
                method,
                sessions,
                took_ms = took.as_millis() as u64,
                ok = result.is_ok(),
                "slow analytics pass"
            );
        } else if took >= Duration::from_millis(200) {
            tracing::info!(
                method,
                sessions,
                took_ms = took.as_millis() as u64,
                ok = result.is_ok(),
                "analytics pass"
            );
        } else {
            tracing::debug!(
                method,
                sessions,
                took_ms = took.as_millis() as u64,
                ok = result.is_ok(),
                "analytics pass"
            );
        }
        result
    }
    async fn observe(
        self: &Arc<Self>,
        method: &'static str,
        params: Value,
        sessions: &std::sync::atomic::AtomicUsize,
        pass: Pass,
    ) -> Result<Value> {
        let engine = self
            .engine
            .as_ref()
            .context("analytics session source unavailable")?;
        let mut path = "/sessions?include_archived=true&include_empty=true";
        if matches!(pass, Pass::Background { archived: false }) {
            path = "/sessions?include_empty=true";
        }
        let raw = tokio::time::timeout(
            Duration::from_secs(15),
            engine.request(Command::Request {
                method: "GET".into(),
                path: path.into(),
                payload: None,
            }),
        )
        .await
        .context("analytics session source timed out")??;
        let rows = raw
            .as_array()
            .context("analytics session source returned invalid rows")?
            .iter()
            .map(|row| self.row(row.clone()))
            .collect::<Vec<_>>();
        sessions.store(rows.len(), std::sync::atomic::Ordering::Relaxed);
        let watcher = self.clone();
        tokio::task::spawn_blocking(move || {
            let now = chrono::Utc::now().timestamp_millis();
            if matches!(pass, Pass::Query) {
                watcher
                    .service
                    .observe_and_read(method, &params, &rows, &watcher.roots(), now)
            } else {
                watcher
                    .service
                    .observe_in_background(method, &params, &rows, &watcher.roots(), now)
            }
        })
        .await?
    }
    /// An engine row with what this hub knows of the session.
    fn row(&self, row: Value) -> Value {
        let row = crate::services::sessions::snapshots::compat(row);
        let mut row = self.enrichers.apply(row);
        let id = crate::services::sessions::row::SessionRow::new(&row).id_str();
        let from = self.lifecycle.as_ref().and_then(|l| l.copied_from(id));
        if let Some((source, at)) = from {
            row["copiedFrom"] = json!({"sessionId": source, "at": at});
        }
        row
    }
    /// Count what a stopped session used up to its end, before it is deleted
    /// from History: a pass may be a minute behind. `row` is the engine's.
    pub(crate) async fn count_last(self: &Arc<Self>, row: Value) -> Result<()> {
        // No pass reads a session the engine only has in its History any
        // more: the last one that did counted it.
        if row["history"] == true {
            return Ok(());
        }
        let (watcher, row) = (self.clone(), self.row(row));
        let now = chrono::Utc::now().timestamp_millis();
        tokio::task::spawn_blocking(move || watcher.service.count_last(&row, &watcher.roots(), now))
            .await?
    }
    /// Own and join this task. Query work is allowed to finish before stop returns;
    /// no detached blocking transcript fold can outlive the backend owner.
    pub async fn run(self: Arc<Self>, hub: crate::Handle) -> Result<()> {
        let mut cancelled = self.cancelled.subscribe();
        if *cancelled.borrow() {
            return Ok(());
        }
        tokio::select! {_=cancelled.changed()=>return Ok(()),r=hub.ready()=>{r?;}}
        let Some(engine) = &self.engine else {
            let _ = cancelled.changed().await;
            return Ok(());
        };
        let mut updates = engine.subscribe()?;
        // Engine updates arrive many times a second while agents work; a pass
        // follows them at most every ACTIVE_PASS, and otherwise every
        // IDLE_PASS. Archived sessions only change by being archived, so a
        // pass reads them every ARCHIVED_PASS. A failed pass retries after
        // RETRY_PASS rather than on the next tick.
        const ACTIVE_PASS: Duration = Duration::from_secs(5);
        const IDLE_PASS: Duration = Duration::from_secs(60);
        const ARCHIVED_PASS: Duration = Duration::from_secs(300);
        const RETRY_PASS: Duration = Duration::from_secs(30);
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut dirty = true;
        let mut last: Option<tokio::time::Instant> = None;
        let mut last_archived: Option<tokio::time::Instant> = None;
        let mut wait = ACTIVE_PASS;
        loop {
            tokio::select! {
             _=cancelled.changed()=>return Ok(()),
             update=updates.recv()=>{match update{Ok(_)|Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>dirty=true,Err(tokio::sync::broadcast::error::RecvError::Closed)=>{if *cancelled.borrow(){return Ok(());}bail!("analytics engine update stream closed");}}},
             _=ticker.tick()=>{
                let since = last.map_or(Duration::MAX, |at| at.elapsed());
                if (dirty && since >= wait) || since >= IDLE_PASS {
                    let archived = last_archived.is_none_or(|at| at.elapsed() >= ARCHIVED_PASS);
                    last = Some(tokio::time::Instant::now());
                    match self.timed("analytics.recent", json!({"limit":1}), Pass::Background { archived }).await {
                        Ok(_) => {
                            dirty = false;
                            wait = ACTIVE_PASS;
                            if archived { last_archived = last; }
                        }
                        Err(error) => {
                            dirty = true;
                            wait = RETRY_PASS;
                            eprintln!("Analytics observation retained previous history: {error:#}");
                        }
                    }
                    if *cancelled.borrow(){return Ok(());}
                }
             }
            }
        }
    }
}
pub(crate) fn install(
    registrar: &mut crate::Registrar,
    service: Arc<Analytics>,
    engine: Option<claudemon::daemon::embedded::EmbeddedClient>,
    profiles: Arc<crate::services::accounts::profiles::Profiles>,
    home: PathBuf,
    enrichers: crate::services::sessions::snapshots::SnapshotEnrichers,
    lifecycle: Option<Arc<Lifecycle>>,
) -> Arc<Watcher> {
    let mut watcher = Watcher::new(service, engine, profiles, home);
    let inner = Arc::get_mut(&mut watcher).expect("new watcher has one owner");
    inner.enrichers = enrichers;
    inner.lifecycle = lifecycle;
    for method in ["analytics.summary", "analytics.recent"] {
        let watcher = watcher.clone();
        registrar.handler(method, move |_, params| {
            let watcher = watcher.clone();
            async move { watcher.query(method, params).await }
        });
    }
    watcher
}
/// What a pass is for: an explicit analytics query folds everything that
/// changed; the watcher's background pass is throttled and reads archived
/// sessions only when `archived`.
#[derive(Clone, Copy)]
enum Pass {
    Query,
    Background { archived: bool },
}
