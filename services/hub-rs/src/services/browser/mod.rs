//! The built-in browser: one headless Chromium the hub drives over a CDP pipe,
//! with an isolated Browser per Session (`docs/architecture/browser.md`, the
//! design and wire contract).
//!
//! Owns the Chromium process, Browsers and their tabs, which Sites may load,
//! live frames, and Recordings of agent runs.
//!
//! Bus namespace: `browser.*`.
pub(crate) mod recordings;

use crate::{
    Registrar,
    services::{Services, namespaces::Context},
};

pub(crate) fn install(registrar: &mut Registrar, services: &Services) {
    registrar.enter(Context::Browser);
    if let (Some(data), Some(config)) = (&services.host.data_dir, &services.config) {
        let store = recordings::Store::open(data, config.clone(), services.handle.clone());
        recordings::install(registrar, &store);
    }
    registrar.leave();
}
