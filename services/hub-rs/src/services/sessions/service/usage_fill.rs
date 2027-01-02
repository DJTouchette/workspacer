//! Usage the engine has not read yet.
//!
//! Usage is folded from each session's transcript, and with nothing saved to
//! resume from (a first start, or an update that counts differently) that is
//! every transcript from its first line: seconds for the loaded sessions
//! together. The list does not wait for it. The projection asks the engine for
//! what it has (`ready_usage`), keeps the usage it already held for a row the
//! engine marks `usage_pending`, and this reads those one at a time beside the
//! live updates, publishing each row as its usage comes in.
use super::*;

/// What a row carries that is read from its transcript.
const USAGE_KEYS: [&str; 5] = [
    "usage",
    "prompt_cache",
    "promptCache",
    "resolved_context_window",
    "resolvedContextWindow",
];

/// Sessions whose usage is still to be read, live ones first.
#[derive(Default)]
pub(super) struct Pending {
    ids: std::sync::Mutex<std::collections::VecDeque<String>>,
    added: tokio::sync::Notify,
}

impl Pending {
    fn add(&self, id: &str, live: bool) {
        let mut ids = self.ids.lock().unwrap();
        if ids.iter().any(|known| known == id) {
            return;
        }
        if live {
            ids.push_front(id.to_owned());
        } else {
            ids.push_back(id.to_owned());
        }
        self.added.notify_one();
    }

    async fn next(&self) -> String {
        loop {
            let next = self.ids.lock().unwrap().pop_front();
            match next {
                Some(id) => return id,
                None => self.added.notified().await,
            }
        }
    }
}

/// `to` with the usage `from` holds, and none of its own.
fn with_usage_of(mut to: Value, from: Option<&Value>) -> Value {
    let Some(row) = to.as_object_mut() else {
        return to;
    };
    for key in USAGE_KEYS {
        row.remove(key);
        if let Some(value) = from.and_then(|from| from.get(key)) {
            row.insert(key.into(), value.clone());
        }
    }
    to
}

impl Sessions {
    /// The projection of a `ready_usage` row. One whose usage is not read yet
    /// is queued for it, and keeps what the projection knew meanwhile.
    pub(super) fn ready_row(&self, mut row: Value) -> Value {
        let pending = row
            .as_object_mut()
            .is_some_and(|row| row.remove("usage_pending").is_some());
        let row = snapshots::compat(row);
        if !pending {
            return row;
        }
        let id = SessionRow::new(&row).id_str().to_owned();
        self.usage_pending
            .add(&id, crate::services::sessions::roster::live(&row));
        let rows = self.rows.read().unwrap();
        with_usage_of(row, rows.get(id.as_str()))
    }

    /// Have the engine read each pending session's transcript, and name it on
    /// `read` once done. Never ends.
    pub(super) async fn read_pending_usage(
        &self,
        read: tokio::sync::mpsc::UnboundedSender<String>,
    ) {
        loop {
            let id = self.usage_pending.next().await;
            let Ok(path) = segment(&id).map(|id| format!("/sessions/{id}")) else {
                continue;
            };
            match self.request("GET", path, None).await {
                Ok(_) => drop(read.send(id)),
                Err(error) => eprintln!("session usage was not read: {error}"),
            }
        }
    }

    /// Put the usage just read on the session's row, and publish the row if
    /// that changed it. Only the usage: everything else about the session
    /// arrives with its own update, which wakes and the sidebar observe.
    ///
    /// Asked for again rather than carried here, on the task that applies the
    /// updates, so it never replaces newer usage with older.
    pub(super) async fn usage_read(&self, id: &str) -> Result<()> {
        let path = format!("/sessions/{}?ready_usage=true", segment(id)?);
        let row = match self.request("GET", path, None).await {
            Ok(row) => self.ready_row(row),
            Err(error) => {
                eprintln!("session usage was not read: {error}");
                return Ok(());
            }
        };
        let _mutation = self.mutations.lock().await;
        {
            let mut rows = self.rows.write().unwrap();
            let Some(known) = rows.get_mut(id) else {
                return Ok(());
            };
            let next = with_usage_of(known.clone(), Some(&row));
            if next == *known {
                return Ok(());
            }
            *known = next;
        }
        self.republish(id, "session usage").await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claudemon::daemon::{
        ServeConfig,
        embedded::{EmbeddedDaemon, Options as EngineOptions},
    };
    use std::time::Duration;

    #[test]
    fn live_sessions_are_read_first_and_each_once() {
        let pending = Pending::default();
        for (id, live) in [("a", false), ("b", false), ("c", true), ("a", true)] {
            pending.add(id, live);
        }
        let ids: Vec<String> = pending.ids.lock().unwrap().iter().cloned().collect();
        assert_eq!(ids, ["c", "a", "b"]);
    }

    /// The first start after an update that saved no usage: the list is there
    /// before any transcript is read, and each row's usage follows.
    #[tokio::test]
    async fn the_seed_does_not_wait_for_transcripts_and_their_usage_follows() -> Result<()> {
        let _single_engine = crate::backend::ENGINE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir()?;
        claudemon::session::transcript::allow_root(dir.path());
        let mut engine = EmbeddedDaemon::start_with_options(
            ServeConfig {
                host: "127.0.0.1".into(),
                hook_port: 0,
                api_port: 0,
                db_path: dir.path().join("state.db"),
            },
            EngineOptions {
                usage_poll_on_boot: Some(false),
            },
        )?;
        let ready = engine.ready().await?;
        let mut hooks = engine.client().subscribe()?;
        let turn = json!({"type":"assistant","message":{"id":"m1","model":"claude-opus-4-8",
            "usage":{"input_tokens":1_000_000,"output_tokens":0}}});
        let http = reqwest::Client::new();
        for (id, padding) in [("short", 0), ("long", 17 * 1024 * 1024)] {
            let transcript = dir.path().join(format!("{id}.jsonl"));
            std::fs::write(&transcript, format!("{turn}\n{}\n", " ".repeat(padding)))?;
            http.post(format!("http://{}/hook", ready.hook_addr))
                .json(&json!({"hook_event_name":"SessionStart","session_id":id,
                    "cwd":dir.path(),"transcript_path":transcript}))
                .send()
                .await?
                .error_for_status()?;
        }
        let update = loop {
            let update = tokio::time::timeout(Duration::from_secs(5), hooks.recv()).await??;
            if update.session_id == "long" {
                break update;
            }
        };
        let hub = crate::Hub::start(crate::Options::default())?;
        hub.ready().await?;
        let viewer = crate::client::Client::connect(&hub.handle()).await?;
        let mut events = viewer.events();
        viewer.topics(["sessions.snapshot".into()].into()).await?;
        let service = Arc::new(Sessions {
            pull_requests: None,
            ticket_proposals: None,
            references: None,
            dismissals: Default::default(),
            confirmed: Default::default(),
            tokens: None,
            config_dir: None,
            home_dir: Default::default(),
            mutations: tokio::sync::Mutex::new(()),
            publishing: Default::default(),
            engine: engine.client(),
            rows: Default::default(),
            remote_proxies: Default::default(),
            roster: Default::default(),
            hub: hub.handle(),
            lifecycle: None,
            fleet: Arc::new(crate::services::fleet::hooks::SessionHooks::default()),
            history: None,
            lineage: None,
            wakes: None,
            workflow_artifacts: None,
            enrichers: Default::default(),
            titles: None,
            queue: Default::default(),
            announced: Default::default(),
            idle_resumes: Default::default(),
            sent: Default::default(),
            evicted: Default::default(),
            usage_pending: Default::default(),
            turn_ends: Default::default(),
            finishing: Default::default(),
            chat_items: Default::default(),
        });
        let row = |id: &str| service.rows.read().unwrap()[id].clone();

        service.seed(false).await?;
        assert_eq!(
            row("short")["usage"]["costUSD"],
            5.0,
            "cheap to read: there"
        );
        let long = row("long");
        assert_eq!(long["sessionId"], "long", "listed");
        assert!(long.get("usage").is_none(), "unknown, not zero: {long}");
        assert!(
            long.get("usage_pending").is_none(),
            "the engine's word only"
        );

        // An update to a session still being read is shown at once too.
        let mut deferred = DeferredHistory::new(None);
        let long = super::Changed {
            id: "long".into(),
            started: false,
            worked: false,
        };
        assert!(service.refresh(&long, &mut deferred).await?);
        let shown = tokio::time::timeout(Duration::from_secs(5), events.recv()).await??;
        assert!(shown.data.unwrap().get("usage").is_none());

        // The observer reads it, and publishes what that found.
        let (updates, receiver) = broadcast::channel(4);
        let observer = tokio::spawn(service.clone().observe(receiver));
        let filled = tokio::time::timeout(Duration::from_secs(30), events.recv()).await??;
        let filled = filled.data.unwrap();
        assert_eq!(filled["sessionId"], "long");
        assert_eq!(filled["usage"]["costUSD"], 5.0);
        assert_eq!(filled["usage"], row("long")["usage"]);

        // Once read, updates carry it, and nothing is published for the
        // session whose usage was there from the start.
        updates.send(update)?;
        let next = tokio::time::timeout(Duration::from_secs(5), events.recv()).await??;
        let next = next.data.unwrap();
        assert_eq!(next["sessionId"], "long");
        assert_eq!(next["usage"]["costUSD"], 5.0);
        assert!(events.try_recv().is_err());

        observer.abort();
        let _ = observer.await;
        viewer.close();
        hub.shutdown()?;
        engine.shutdown().await?;
        Ok(())
    }

    #[test]
    fn a_pending_row_keeps_the_usage_already_known() {
        let known = json!({"sessionId":"a","mode":"input","usage":{"costUSD":1.0},
            "promptCache":{"ttlSeconds":300}});
        let row = with_usage_of(json!({"sessionId":"a","mode":"responding"}), Some(&known));
        assert_eq!(
            row,
            json!({"sessionId":"a","mode":"responding","usage":{"costUSD":1.0},
                "promptCache":{"ttlSeconds":300}})
        );
        // Usage that says less than before replaces it whole.
        let row = with_usage_of(row, Some(&json!({"usage":{"costUSD":2.0}})));
        assert_eq!(
            row,
            json!({"sessionId":"a","mode":"responding","usage":{"costUSD":2.0}})
        );
    }
}
