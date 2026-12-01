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
    Handle, Options,
    services::{accounts::profiles::Profiles, configured_dir, namespaces::Context},
};
use std::sync::Arc;

/// Registers Usage & Routing: the routing service (with its usage sampler)
/// and, when this hub owns an engine, the headless analytics store.
pub(crate) fn install(options: Options, handle: &Handle) -> anyhow::Result<Options> {
    let mut options = options.enter(Context::Usage);
    if let Some(service) = options.routing.clone() {
        let engine = options.engine.clone();
        options = routing::install(options, service, engine, handle.clone());
    }
    // Catalog-only composition leaves analytics to the desktop provider.
    // An unavailable local source must not claim and shadow that capability.
    if let (Some(directory), Some(home)) = (configured_dir(&options), options.home_dir.clone())
        && options.engine.is_some()
    {
        let store = Arc::new(analytics::Analytics::open(
            directory.join("headless-analytics.sqlite"),
            Arc::new(pricing::Pricing::new(home.clone())),
        )?);
        let (configured, watcher) = analytics::install(
            options,
            store,
            Arc::new(Profiles::new(directory.clone())),
            home,
        );
        options = configured;
        options.analytics_watcher = Some(watcher);
    }
    Ok(options.leave())
}
