//! The built-in browser: one headless Chromium the hub drives over a CDP pipe,
//! with an isolated Browser per Session (`docs/architecture/browser.md`, the
//! design and wire contract).
//!
//! Owns the Chromium process, Browsers and their tabs, which Sites may load,
//! live frames, and Recordings of agent runs.
//!
//! - `chromium` finds and runs the program; `cdp` talks to it.
//! - `sites` says what may load; `world` is what the hub knows of its
//!   browsers, and `service` keeps the two and Chromium in step.
//! - `page`, `keys`, `pick` and `snapshot` work one page; `agent` and `owner` are the
//!   two sides' methods, which `handlers` puts on the bus.
//! - `recordings` keeps runs on disk.
//!
//! Bus namespace: `browser.*`.
mod agent;
pub(crate) mod asks;
mod cdp;
mod chromium;
mod handlers;
mod keys;
mod owner;
mod page;
mod pick;
pub(crate) mod recordings;
mod service;
mod sites;
mod snapshot;
mod world;

pub use service::{Browsers, Tuning};
pub(crate) use world::YOU;

use crate::{
    Handle, Options, Registrar,
    services::{Endpoints, Rows, Services, namespaces::Context, shell::config::Config},
};
use std::sync::Arc;

/// The browser of a hub that runs Sessions; a control plane has none.
pub(crate) fn open(
    host: &Options,
    hub: Handle,
    endpoints: &Endpoints,
    rows: Rows,
    config: Option<Arc<Config>>,
    asks: Arc<asks::Asks>,
) -> Option<Arc<Browsers>> {
    if host.control_plane_only || host.browser.off {
        return None;
    }
    let recordings = match (&host.data_dir, &config) {
        (Some(data), Some(config)) => {
            Some(recordings::Store::open(data, config.clone(), hub.clone()))
        }
        _ => None,
    };
    Some(Browsers::new(service::Host {
        hub,
        rows,
        config,
        asks,
        config_dir: host.config_dir.clone(),
        engine: host.engine.clone(),
        listeners: [endpoints.address, endpoints.mcp_address]
            .into_iter()
            .flatten()
            .collect(),
        recordings,
        tuning: host.browser.clone(),
    }))
}

pub(crate) fn install(registrar: &mut Registrar, services: &Services) {
    registrar.enter(Context::Browser);
    if let Some(browsers) = &services.browsers {
        if let Some(boards) = &services.boards {
            let _ = browsers.boards.set(boards.clone());
        }
        browsers.start();
        handlers::install(registrar, browsers);
        if let Some(store) = browsers.recordings() {
            recordings::install(registrar, store);
        }
    }
    registrar.leave();
}
