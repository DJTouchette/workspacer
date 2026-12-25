//! Artifacts: pages agents make for the user (`docs/architecture/artifacts.md`,
//! the design and wire contract). An agent sends the content; the hub adds the
//! design, the user's theme in it, and serves the page to this machine alone.
//!
//! - `store` keeps artifacts, and the pictures agents add before they publish.
//! - `check` reads what an agent sent and says what will not work.
//! - `design` is how pages look; `page` puts one together.
//! - `serve` is the web server the built-in browser opens them from.
//!
//! Bus namespace: `artifacts.*`.
mod check;
mod design;
mod handlers;
mod page;
mod picture;
mod serve;
mod store;

use crate::{Options, Registrar, services::Services, services::namespaces::Context};
use anyhow::Result;
use std::{net::SocketAddr, path::PathBuf, sync::Arc, sync::OnceLock};

pub struct Artifacts {
    store: store::Store,
    design: design::Designs,
    /// Where pages are served; unset when no port could be had.
    address: OnceLock<SocketAddr>,
    server: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// The artifacts of a hub that runs Sessions and keeps data.
pub(crate) fn open(host: &Options) -> Option<Arc<Artifacts>> {
    if host.control_plane_only {
        return None;
    }
    let data = host.data_dir.as_ref()?;
    let config: PathBuf = host.config_dir.clone().unwrap_or_else(|| data.clone());
    let store = store::Store::open(data.join("artifacts"))
        .inspect_err(|error| eprintln!("artifacts are off: {error:#}"))
        .ok()?;
    Some(Arc::new(Artifacts {
        store,
        design: design::Designs::open(config),
        address: OnceLock::new(),
        server: Default::default(),
    }))
}

impl Artifacts {
    /// Where `path` (an artifact's id, or one of the owner's own pages) is.
    fn url(&self, path: &str) -> Result<String> {
        let address = self.address.get().ok_or_else(|| {
            anyhow::anyhow!("The hub could not open a port to show artifacts on.")
        })?;
        Ok(format!("http://{address}/{path}/"))
    }

    pub(crate) fn close(&self) {
        if let Some(server) = self.server.lock().unwrap().take() {
            server.abort();
        }
    }
}

pub(crate) async fn install(registrar: &mut Registrar, services: &Services) {
    registrar.enter(Context::Artifacts);
    if let Some(artifacts) = &services.artifacts {
        serve::start(artifacts).await;
        handlers::install(registrar, artifacts);
    }
    registrar.leave();
}
