//! Usage: what sessions cost and how much of each subscription is left.
//!
//! Owns **Usage windows** and quota evidence (`limits`, served by `report`),
//! **pricing**, usage **analytics** and **keep-warm** pings that keep
//! subscription windows running.
//!
//! Bus namespaces: `usage.*`, `pricing.*`, `analytics.*`.
pub mod analytics;
pub(crate) mod keep_warm;
pub mod limits;
pub mod pricing;
pub(crate) mod report;

use crate::{
    Registrar,
    services::{Services, accounts::profiles::Profiles, namespaces::Context},
};
use std::sync::Arc;

/// Registers Usage: the usage report and, when this hub owns an engine, the
/// headless analytics store, whose watcher it returns for the runtime to run.
pub(crate) fn install(
    registrar: &mut Registrar,
    services: &Services,
) -> anyhow::Result<Option<Arc<analytics::Watcher>>> {
    registrar.enter(Context::Usage);
    let host = &services.host;
    // A hub with a state directory serves the usage report.
    if host.config_dir.is_some() {
        let profiles = services
            .configured_dir()
            .zip(host.home_dir.clone())
            .map(|(directory, home)| (Profiles::with_home(directory.clone(), home.clone()), home));
        report::install(
            registrar,
            host.engine.clone().map(report::Daemon::Engine),
            profiles,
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
        let watching = analytics::install(
            registrar,
            store.clone(),
            host.engine.clone(),
            Arc::new(Profiles::new(directory.clone())),
            home,
            services.enrichers.clone(),
            services.lifecycle.clone(),
        );
        let last = watching.clone();
        services.forgetters.count_with(move |row| {
            let last = last.clone();
            async move { last.count_last(row).await }
        });
        services.forgetters.add("its usage", move |gone| {
            let store = store.clone();
            async move {
                tokio::task::spawn_blocking(move || store.forget(&gone.id, gone.known)).await?
            }
        });
        watcher = Some(watching);
    }
    registrar.leave();
    Ok(watcher)
}
