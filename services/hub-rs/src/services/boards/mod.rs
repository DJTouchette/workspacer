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
    services::{
        Services,
        namespaces::Context,
        sessions::{
            chat_items::ChatItems,
            snapshots::{RowLookup, with_auto_title},
        },
    },
};
use anyhow::Result;
use std::{collections::HashMap, net::SocketAddr, path::PathBuf, sync::Arc, sync::OnceLock};

pub struct Boards {
    store: store::Store,
    design: design::Designs,
    /// The sessions, for the name and project of who makes a board.
    /// A Session's row, with the name it goes by.
    session: RowLookup,
    /// Says in its maker's chat that a board was published.
    chat: Arc<ChatItems>,
    /// The user's rules as each Session last heard them.
    heard: std::sync::Mutex<HashMap<String, String>>,
    /// Where pages are served; unset when no port could be had.
    address: OnceLock<SocketAddr>,
    tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

/// The boards of a hub that runs Sessions and keeps data.
pub(crate) fn open(
    host: &Options,
    session: RowLookup,
    chat: Arc<ChatItems>,
) -> Option<Arc<Boards>> {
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
        session,
        chat,
        heard: Default::default(),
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

    /// The key of the owner's own pages, when `url` has it: whoever holds it
    /// can keep, rename and delete boards.
    pub(crate) fn key_in(&self, url: &str) -> Option<String> {
        let key = self.store.server().key;
        url.contains(&key).then_some(key)
    }

    /// The id and title of the board shown at `url`.
    pub(crate) fn board_at(&self, url: &str) -> Option<(String, String)> {
        let path = url.strip_prefix(&format!("http://{}/", self.address.get()?))?;
        let id = path
            .split(['/', '?', '#'])
            .next()
            .filter(|id| store::is_id(id))?;
        let board = self.store.get(id).ok()?;
        Some((board.id, board.title))
    }

    pub(crate) fn close(&self) {
        for task in self.tasks.lock().unwrap().drain(..) {
            task.abort();
        }
    }

    /// The user's rules, for a Session that did not hear them as they are now.
    /// A long conversation read them once, and they may have changed since.
    fn rules_unheard(&self, session: &str) -> Option<String> {
        let rules = self.design.rules();
        let mut heard = self
            .heard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = heard.insert(session.to_owned(), rules.clone());
        (before.unwrap_or_default() != rules && !rules.is_empty()).then_some(rules)
    }

    /// The name of a Session and of the project it works in, as far as known.
    fn maker(&self, session: &str) -> (String, String) {
        let Some(row) = (self.session)(session) else {
            return Default::default();
        };
        let row = with_auto_title(row);
        let first = |keys: &[&str]| {
            keys.iter()
                .find_map(|key| row[*key].as_str().filter(|text| !text.trim().is_empty()))
                .unwrap_or_default()
        };
        let name = store::line(first(&["label"]), 80);
        // The assistant works in a folder of its own, which is no project.
        if row["lookout"] == true {
            return (name, String::new());
        }
        let project = first(&["projectCwd", "cwd"])
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default();
        (name, store::line(project, 80))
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_board_says_who_made_it_and_where() {
        let folder = tempfile::tempdir().unwrap();
        let mut host = Options::default();
        host.data_dir = Some(folder.path().into());
        let session: RowLookup = Arc::new(|id| match id {
            "named" => Some(json!({"label": "Cart fixes", "cwd": "/home/me/shop"})),
            "titled" => Some(json!({"autoTitle": {"title": "Fix carts"}, "cwd": "C:\\shop\\"})),
            "assistant" => Some(json!({"label": "Juno", "lookout": true, "cwd": "/x/lookout"})),
            _ => None,
        });
        let boards = open(&host, session, Default::default()).unwrap();
        for (id, name, project) in [
            ("named", "Cart fixes", "shop"),
            ("titled", "Fix carts", "shop"),
            ("assistant", "Juno", ""),
            ("gone", "", ""),
        ] {
            assert_eq!(boards.maker(id), (name.into(), project.into()), "{id}");
        }
    }
}
