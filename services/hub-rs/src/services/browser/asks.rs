//! The sites agents wait to have allowed, on their sessions' own rows
//! (`browserAsk {id, site, at}`): every client reads the row, so the question
//! shows where the browser itself does not. It is answered with
//! `browser.decideSite`, which the clients that may drive a browser hold.
use super::world::Ask;
use crate::services::sessions::snapshots::SnapshotEnricher;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Mutex, PoisonError},
};
use tokio::sync::mpsc;

/// The oldest open question of each session.
pub(crate) struct Asks {
    open: Mutex<BTreeMap<String, Value>>,
    changed: mpsc::UnboundedSender<String>,
    changes: Mutex<Option<mpsc::UnboundedReceiver<String>>>,
}

impl Default for Asks {
    fn default() -> Self {
        let (changed, changes) = mpsc::unbounded_channel();
        Self {
            open: Mutex::default(),
            changed,
            changes: Mutex::new(Some(changes)),
        }
    }
}

impl Asks {
    /// What `session` waits for now.
    pub(super) fn set(&self, session: &str, ask: Option<&Ask>) {
        let ask = ask.map(|ask| json!({"id": ask.id, "site": ask.site, "at": ask.at}));
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if open.get(session) == ask.as_ref() {
            return;
        }
        match ask {
            Some(ask) => open.insert(session.to_owned(), ask),
            None => open.remove(session),
        };
        let _ = self.changed.send(session.to_owned());
    }

    /// The sessions whose question changed, for the one task that publishes
    /// their rows again.
    pub(crate) fn take_changes(&self) -> Option<mpsc::UnboundedReceiver<String>> {
        self.changes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

impl SnapshotEnricher for Asks {
    fn enrich_snapshot(&self, mut row: Value) -> Value {
        let open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let ask = row["sessionId"].as_str().and_then(|id| open.get(id));
        if let (Some(ask), Some(row)) = (ask.cloned(), row.as_object_mut()) {
            row.insert("browserAsk".into(), ask);
        }
        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_question_is_on_its_own_row_until_it_is_answered() {
        let asks = Asks::default();
        let mut changes = asks.take_changes().unwrap();
        let ask = Ask {
            id: "q1".into(),
            site: "https://example.com".into(),
            url: "https://example.com/a?token=x".into(),
            at: 5,
        };
        asks.set("a", None);
        asks.set("a", Some(&ask));
        asks.set("a", Some(&ask));
        assert_eq!(changes.try_recv().unwrap(), "a");
        assert!(changes.try_recv().is_err(), "said once");
        let row = |id: &str| asks.enrich_snapshot(json!({"sessionId": id}));
        assert_eq!(
            row("a")["browserAsk"],
            json!({"id":"q1","site":"https://example.com","at":5}),
            "the site, not the address"
        );
        assert!(row("b").get("browserAsk").is_none());
        asks.set("a", None);
        assert_eq!(changes.try_recv().unwrap(), "a");
        assert!(row("a").get("browserAsk").is_none());
    }
}
