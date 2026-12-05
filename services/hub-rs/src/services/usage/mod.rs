//! Usage & Routing: what sessions cost and where the next one should run.
//!
//! Owns **Usage windows** and quota evidence (`limits`), **pricing**, usage
//! **analytics**, the **routing policy** (`routing`, with its compiled
//! `routing.default.yaml` matrix) and **keep-warm** pings that keep
//! subscription windows running.
//!
//! Bus namespaces: `usage.*`, `routing.*`, `pricing.*`, `analytics.*`.
pub mod analytics;
pub(crate) mod keep_warm;
pub mod limits;
pub mod pricing;
pub mod routing;

use crate::{
    Registrar,
    services::{Services, accounts::profiles::Profiles, namespaces::Context},
};
use std::sync::Arc;

/// Registers Usage & Routing: the routing service (with its usage sampler)
/// and, when this hub owns an engine, the headless analytics store, whose
/// watcher it returns for the runtime to run.
pub(crate) fn install(
    registrar: &mut Registrar,
    services: &Services,
) -> anyhow::Result<Option<Arc<analytics::Watcher>>> {
    registrar.enter(Context::Usage);
    let host = &services.host;
    if let Some(service) = services.routing.clone() {
        // Decisions skip providers that cannot launch here, by the same
        // rule `launch.providers` reports.
        if let Some(config) = services.config.clone() {
            service.set_readiness(Arc::new(move || {
                crate::services::launch::models::readiness(&config.get())
            }));
        }
        routing::install(
            registrar,
            service,
            host.engine.clone().map(routing::Daemon::Engine),
            services.handle.clone(),
        );
    }
    // Catalog-only composition leaves analytics to the provider that owns the
    // engine (a hub-only control plane's upstream worker).
    // An unavailable local source must not claim and shadow that capability.
    let mut watcher = None;
    if let (Some(directory), Some(home)) = (services.configured_dir(), host.home_dir.clone())
        && host.engine.is_some()
    {
        let store = Arc::new(analytics::Analytics::open(
            directory.join("headless-analytics.sqlite"),
            Arc::new(pricing::Pricing::new(home.clone())),
        )?);
        watcher = Some(analytics::install(
            registrar,
            store,
            host.engine.clone(),
            Arc::new(Profiles::new(directory.clone())),
            home,
            services.enrichers.clone(),
        ));
    }
    registrar.leave();
    Ok(watcher)
}
