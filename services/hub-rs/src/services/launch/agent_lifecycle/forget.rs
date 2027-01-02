//! What stays of a launch once its session is deleted from History.
use super::*;
use std::collections::HashSet;

/// The mark of such a record. An older hub reads it as a launch that says
/// nothing about itself.
const FORGOTTEN: &str = "forgotten";
/// The other ids its provider knew it by.
const CONVERSATIONS: &str = "conversations";

/// What [`Lifecycle::forget`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Forgotten {
    /// The session is running (again): nothing was changed.
    Live,
    /// No record, or nothing left in it to remove.
    Nothing,
    Cleared,
}

impl LaunchRecord {
    /// Its session was deleted from History: only its id is still known, so
    /// there is nothing here to resume, fork or continue.
    pub fn forgotten(&self) -> bool {
        self.metadata[FORGOTTEN] == true
    }

    /// Drop every word about the session. The record itself stays: its id
    /// must not be given out again or come back as an outside conversation,
    /// and its credential may still be waiting to be revoked.
    fn forget(&mut self, conversations: Vec<String>) {
        let old = std::mem::take(&mut self.metadata);
        let mut kept = json!({});
        kept[FORGOTTEN] = json!(true);
        if !conversations.is_empty() {
            kept[CONVERSATIONS] = json!(conversations);
        }
        // Decided about this id, and still asked: an agent that names it as
        // its parent, and a conversation strangers wrote in.
        if old["lookout"] == true {
            kept["lookout"] = json!(true);
        }
        if old["settings"]["toolsAsk"] == true {
            kept["settings"] = json!({"toolsAsk": true});
        }
        if old.get("dispatchAdmission").is_some() {
            // Its workflow step is still reserved. Recovery gives that back
            // for a launch that has no receipt and never reached the engine.
            kept["dispatchAdmission"] = json!({});
            for id in ["launchOperationId", "workflowReservationToken", "taskId"] {
                if let Some(value) = old.get(id) {
                    kept[id] = value.clone();
                }
            }
            self.engine_attempted = false;
        }
        self.metadata = kept;
        self.cwd = "".into();
        self.receipt = None;
    }
}

impl Lifecycle {
    /// `session` was deleted from History: strip its record. One that runs
    /// again by now is left as it is. `conversations`: the other ids its
    /// provider knew it by, not to come back as outside conversations either.
    pub async fn forget(&self, session: &str, conversations: Vec<String>) -> Result<Forgotten> {
        self.discard_prewarm(Some(session)).await;
        let operation = self.operations.lock().await;
        // A launch the last run left behind still reads as running.
        let settled = self.reconcile_held(&operation).await;
        let Some(record) = self.record(session) else {
            return Ok(Forgotten::Nothing);
        };
        if matches!(record.phase, Phase::Preparing | Phase::Running) {
            settled?;
            return Ok(Forgotten::Live);
        }
        if record.forgotten() {
            return Ok(Forgotten::Nothing);
        }
        self.update(|rows| {
            if let Some(row) = rows.get_mut(session) {
                row.forget(conversations);
            }
            Ok(())
        })?;
        Ok(Forgotten::Cleared)
    }

    /// The id of every session ever started here, and the other ones the
    /// deleted ones had.
    pub fn conversations(&self) -> HashSet<String> {
        let rows = self.rows.lock().unwrap();
        let mut ids = HashSet::new();
        for (id, row) in rows.iter() {
            ids.insert(id.clone());
            let others = row.metadata[CONVERSATIONS].as_array();
            let others = others.into_iter().flatten().filter_map(Value::as_str);
            ids.extend(others.map(str::to_owned));
        }
        ids
    }

    /// The outside conversation `session` continues a copy of, and when it
    /// was copied (Unix milliseconds).
    pub fn copied_from(&self, session: &str) -> Option<(String, i64)> {
        let rows = self.rows.lock().unwrap();
        let from = &rows.get(session)?.metadata["forkedFrom"];
        let at = from["outside"]["at"].as_i64()?;
        Some((from["sessionId"].as_str()?.to_owned(), at))
    }
}
