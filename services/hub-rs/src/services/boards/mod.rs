//! Boards: pages agents make for the user (`docs/architecture/boards.md`,
//! the design and wire contract). An agent sends the content; the hub adds the
//! design, the user's theme in it, and serves the page to this machine alone.
//!
//! - `store` keeps boards, and the pictures agents add before they publish.
//! - `check` reads what an agent sent and says what will not work.
//! - `design` is how pages look; `page` puts one together.
//! - `serve` is the web server the built-in browser opens them from.
//!
//! Bus namespace: `boards.*`.
mod check;
mod design;
mod handlers;
mod page;
mod picture;
mod serve;
mod store;

use crate::{
    Options, Registrar,
    services::{Rows, Services, namespaces::Context},
};
use anyhow::Result;
use std::{net::SocketAddr, path::PathBuf, sync::Arc, sync::OnceLock};

pub struct Boards {
    store: store::Store,
    design: design::Designs,
    /// The sessions, for the name and project of who makes a board.
    rows: Rows,
    /// Where pages are served; unset when no port could be had.
    address: OnceLock<SocketAddr>,
    tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

/// The boards of a hub that runs Sessions and keeps data.
pub(crate) fn open(host: &Options, rows: Rows) -> Option<Arc<Boards>> {
    if host.control_plane_only {
        return None;
    }
    let data = host.data_dir.as_ref()?;
    let config: PathBuf = host.config_dir.clone().unwrap_or_else(|| data.clone());
    let store = store::Store::open(data.join("boards"))
        .inspect_err(|error| eprintln!("boards are off: {error:#}"))
        .ok()?;
    Some(Arc::new(Boards {
        store,
        design: design::Designs::open(config),
        rows,
        address: OnceLock::new(),
        tasks: Default::default(),
    }))
}

impl Boards {
    /// Where `path` (a board's id, or one of the owner's own pages) is.
    fn url(&self, path: &str) -> Result<String> {
        let address = self
            .address
            .get()
            .ok_or_else(|| anyhow::anyhow!("The hub could not open a port to show boards on."))?;
        Ok(format!("http://{address}/{path}/"))
    }

    pub(crate) fn close(&self) {
        for task in self.tasks.lock().unwrap().drain(..) {
            task.abort();
        }
    }

    /// The name of a Session and of the project it works in, as far as known.
    fn maker(&self, session: &str) -> (String, String) {
        let rows = self
            .rows
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(row) = rows.get(session) else {
            return Default::default();
        };
        let first = |keys: &[&str]| {
            keys.iter()
                .find_map(|key| row[*key].as_str().filter(|text| !text.trim().is_empty()))
                .unwrap_or_default()
        };
        let project = first(&["projectCwd", "cwd"])
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default();
        let name = first(&["label", "customName", "name", "title"]);
        (store::line(name, 80), store::line(project, 80))
    }

    /// Delete what expired, now and every hour.
    fn sweep_hourly(self: &Arc<Self>) {
        let boards = self.clone();
        let task = tokio::spawn(async move {
            let mut hour = tokio::time::interval(std::time::Duration::from_secs(3600));
            loop {
                hour.tick().await;
                let boards = boards.clone();
                let sweep = move || boards.store.sweep(boards.design.now().keep_for.days());
                let _ = tokio::task::spawn_blocking(sweep).await;
            }
        });
        self.tasks.lock().unwrap().push(task);
    }
}

pub(crate) async fn install(registrar: &mut Registrar, services: &Services) {
    registrar.enter(Context::Boards);
    if let Some(boards) = &services.boards {
        serve::start(boards).await;
        boards.sweep_hourly();
        handlers::install(registrar, boards);
    }
    registrar.leave();
}
