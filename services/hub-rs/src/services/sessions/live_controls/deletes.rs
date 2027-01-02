//! Deleting a session from History (`sessions.forget`).
//!
//! What is known of a session is in many stores, and the engine's row goes
//! first: without it no screen lists the session any more, so nobody could
//! ask again for what a failure or a crash left behind. A delete is therefore
//! on disk before the engine is asked, until its last step is done, and the
//! hub finishes the ones it finds: when it starts, and every [`PAUSE`]. Only
//! what the engine no longer has: a session it still has, or has again, is in
//! History, may have been used since, and is deleted only when asked.
use super::*;
use crate::services::sessions::forget::Gone;
use claudemon::daemon::embedded::CommandRejected;
use std::{
    collections::BTreeMap,
    sync::{Mutex, Weak},
};

/// How long after a failure an unfinished delete is tried again, at most.
const PAUSE: Duration = Duration::from_secs(30);

/// A delete that is not finished.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Unfinished {
    /// As [`Gone::known`].
    known: bool,
    /// The other ids its provider knew it by, as the engine told.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    conversations: Vec<String>,
}

/// The unfinished deletes by session id. The file holds nothing about the
/// sessions but ids.
#[derive(Default)]
pub(super) struct Deletes {
    path: Option<PathBuf>,
    rows: Mutex<BTreeMap<String, Unfinished>>,
    /// One delete at a time: a second one for the same session, or the hub's
    /// own try, finds what the first left.
    turn: tokio::sync::Mutex<()>,
}

impl Deletes {
    pub fn open(path: Option<PathBuf>) -> Self {
        let read = path.as_ref().map(std::fs::read);
        let rows = match read {
            Some(Ok(bytes)) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                eprintln!("the list of unfinished deletes cannot be read: {error}");
                BTreeMap::new()
            }),
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => {
                eprintln!("the list of unfinished deletes cannot be read: {error}");
                BTreeMap::new()
            }
            _ => BTreeMap::new(),
        };
        Self {
            path,
            rows: Mutex::new(rows),
            turn: Default::default(),
        }
    }

    fn get(&self, id: &str) -> Option<Unfinished> {
        self.rows.lock().unwrap().get(id).cloned()
    }

    fn ids(&self) -> Vec<String> {
        self.rows.lock().unwrap().keys().cloned().collect()
    }

    /// `None` when it is finished.
    fn set(&self, id: &str, row: Option<Unfinished>) -> Result<()> {
        let mut rows = self.rows.lock().unwrap();
        if rows.get(id) == row.as_ref() {
            return Ok(());
        }
        let mut next = rows.clone();
        match row {
            Some(row) => next.insert(id.to_owned(), row),
            None => next.remove(id),
        };
        if let Some(path) = &self.path {
            crate::services::platform::blocking(|| {
                crate::services::platform::atomic_json(path, &json!(next), true)
            })?;
        }
        *rows = next;
        Ok(())
    }

    /// Over, one way or the other. Kept when that cannot be saved: trying it
    /// again then finds nothing to do.
    fn end(&self, id: &str) {
        if let Err(error) = self.set(id, None) {
            eprintln!("a finished delete is still listed as unfinished: {error:#}");
        }
    }
}

/// What came of a delete that was not refused or cut short.
pub(super) enum Done {
    /// The receipt.
    Deleted(Value),
    /// It is out of History, but something is left that Workspacer removes by
    /// itself: what to tell.
    Left(String),
    /// Nothing was touched, as it runs: what to tell.
    Runs(&'static str),
    /// Nothing was touched, as [`Asked::Age`] found that it must stay.
    Kept,
}

/// Who asks for a delete.
enum Asked {
    User,
    /// The time the settings say is over.
    Age(MayGo),
    /// Nobody now: it is one that was not finished.
    Again,
}

/// What this hub still had about a session the engine deleted.
enum Here {
    /// It is gone; whether there was anything.
    Cleared(bool),
    /// Some of it is still there.
    Left(String),
    /// It was started again, and what is here is that one's.
    Runs,
}

impl Controls {
    /// `sessions.forget`: delete a stopped session from History for good.
    pub(super) async fn forget(self: &Arc<Self>, params: Target) -> Result<Value> {
        let id = session(&params.session_id).to_owned();
        segment(&id)?;
        // In a task of its own: a client that hangs up must not stop it
        // halfway.
        let controls = self.clone();
        match tokio::spawn(async move { controls.delete(&id, Asked::User).await }).await?? {
            Done::Deleted(receipt) => Ok(receipt),
            Done::Left(why) => bail!(why),
            Done::Runs(why) => bail!(why),
            Done::Kept => bail!("This session was not deleted"),
        }
    }

    /// Delete a session whose chat was kept for as long as the settings say
    /// (`sessions::retention`), as [`Self::forget`] does. One that is refused
    /// or cut short before the engine deleted it is not tried again: it is
    /// still in History then ([`Asked::Again`]), and due again later. What is
    /// left of one that is out of History is an error, which says so.
    pub(super) async fn expire(&self, id: &str, may_go: MayGo) -> Result<Expired> {
        segment(id)?;
        Ok(match self.delete(id, Asked::Age(may_go)).await? {
            Done::Deleted(_) => Expired::Deleted,
            Done::Left(why) => bail!(why.replacen("This session", "An old session", 1)),
            Done::Runs(_) | Done::Kept => Expired::Kept,
        })
    }

    async fn delete(&self, id: &str, asked: Asked) -> Result<Done> {
        let _turn = self.deletes.turn.lock().await;
        let before = self.deletes.get(id);
        if matches!(asked, Asked::Again) && (before.is_none() || self.in_history(id).await?) {
            self.deletes.end(id);
            return Ok(Done::Deleted(Value::Null));
        }
        if self.proxies.read().unwrap().contains_key(id) {
            bail!("History has no session {id}");
        }
        let row = match self.request("GET", format!("/sessions/{id}"), None).await {
            Ok(row) => Some(row),
            Err(error) if status(&error) == Some(404) => None,
            Err(error) => return Err(error),
        };
        let mut delete = before.clone().unwrap_or_default();
        delete.known |= row.is_some() || self.launched(id);
        // What it cost stays in the totals, and can only be read before.
        if let Some(row) = row {
            self.forgetters.count(row).await.map_err(|error| {
                anyhow::anyhow!(
                    "This session was not deleted: what it used could not be counted first ({error:#}). Try again later."
                )
            })?;
        }
        self.deletes
            .set(id, Some(delete.clone()))
            .map_err(|error| {
                anyhow::anyhow!(
                    "This session was not deleted: that could not be noted ({error:#})."
                )
            })?;
        // Last, as the delete may have waited for others.
        if let Asked::Age(may_go) = asked {
            let may_go = may_go.await;
            if !matches!(may_go, Ok(true)) {
                self.deletes.end(id);
                return may_go.map(|_| Done::Kept);
            }
        }
        let receipt = match self
            .request("POST", format!("/sessions/{id}/forget"), Some(json!({})))
            .await
        {
            Ok(receipt) => {
                delete.known = true;
                let told = serde_json::from_value(receipt["conversations"].clone());
                delete.conversations = told.unwrap_or_default();
                if let Err(error) = self.deletes.set(id, Some(delete.clone())) {
                    eprintln!("a delete goes on though it could not be noted: {error:#}");
                }
                Some(receipt)
            }
            Err(error) => match status(&error) {
                // It runs: nothing here is touched.
                Some(409) => {
                    self.deletes.end(id);
                    return Ok(Done::Runs(
                        "This session is still running; stop it before deleting it from History",
                    ));
                }
                // Nothing there, or an earlier try deleted that part.
                Some(404) => None,
                _ => bail!(
                    "This session could not be deleted now ({error:#}). It is still in History; try again later."
                ),
            },
        };
        let held = match self.forget_here(id, delete).await? {
            Here::Cleared(held) => held,
            Here::Left(why) => return Ok(Done::Left(why)),
            Here::Runs => {
                return Ok(Done::Runs(
                    "This session was started again; stop it before deleting it from History",
                ));
            }
        };
        self.deletes.end(id);
        if receipt.is_none() && !held && before.is_none() {
            bail!("History has no session {id}");
        }
        // Nothing the hub or the user could do again: only to be known.
        if let Some(why) = receipt
            .as_ref()
            .and_then(|receipt| receipt["chat_left"].as_str())
        {
            return Ok(Done::Left(format!(
                "This session is deleted from History, but the text of its chat is still on this computer: {why}. Workspacer tries again each time it starts."
            )));
        }
        Ok(Done::Deleted(json!({
            "ok": true,
            "sessionId": id,
            "transcriptCopyRemoved":
                receipt.is_some_and(|receipt| receipt["transcript_copy_removed"] == true),
        })))
    }

    /// Whether the engine has session `id`, running or stopped.
    async fn in_history(&self, id: &str) -> Result<bool> {
        let asked = Some(json!({"ids": [id]}));
        let answer = self.request("POST", "/history/known".into(), asked).await?;
        Ok(answer["known"] == json!([id]))
    }

    /// Whether this hub launched `id`, and has not deleted it.
    fn launched(&self, id: &str) -> bool {
        let record = self.lifecycle.as_ref().and_then(|l| l.record(id));
        record.is_some_and(|record| !record.forgotten())
    }

    /// Drop what this hub keeps about session `id`, which the engine no
    /// longer has.
    async fn forget_here(&self, id: &str, delete: Unfinished) -> Result<Here> {
        let launch = match &self.lifecycle {
            Some(lifecycle) => lifecycle.forget(id, delete.conversations).await,
            None => Ok(Forgotten::Nothing),
        };
        // Started again since the engine deleted it: what is here is that
        // one's.
        if matches!(launch, Ok(Forgotten::Live)) {
            self.deletes.end(id);
            return Ok(Here::Runs);
        }
        let gone = Gone {
            id: id.to_owned(),
            known: delete.known,
        };
        let mut cleared = self.forgetters.run(&gone).await;
        match launch {
            Ok(launch) => cleared.held |= launch == Forgotten::Cleared,
            Err(error) => {
                let what = format!("what it was started with ({error:#})");
                cleared.left.insert(0, what);
            }
        }
        if !cleared.left.is_empty() {
            return Ok(Here::Left(format!(
                "This session is deleted from History, but some of what Workspacer kept about it is still there: {}. Workspacer removes the rest by itself.",
                cleared.left.join("; ")
            )));
        }
        Ok(Here::Cleared(cleared.held))
    }

    /// Try the unfinished deletes once more. `said` is what was logged about
    /// each: a failure that stays is not repeated every time.
    async fn finish_deletes(&self, said: &mut BTreeMap<String, String>) {
        let unfinished = self.deletes.ids();
        said.retain(|id, _| unfinished.contains(id));
        for id in unfinished {
            let error = match self.delete(&id, Asked::Again).await {
                Ok(Done::Deleted(_) | Done::Kept) => None,
                Ok(Done::Left(why)) => Some(why),
                Ok(Done::Runs(why)) => Some(why.to_owned()),
                Err(error) => Some(format!("{error:#}")),
            };
            if let Some(error) = error
                && said.get(&id) != Some(&error)
            {
                eprintln!("deleting session {id} is not finished: {error}");
                said.insert(id, error);
            }
        }
    }
}

fn status(error: &anyhow::Error) -> Option<u16> {
    let rejected = error.downcast_ref::<CommandRejected>()?;
    Some(rejected.status)
}

/// Finish the deletes a crash or a failure cut short, once the hub is up and
/// from then on.
/// Ends with the handlers, which own `controls`.
pub(super) async fn finish(controls: Weak<Controls>, hub: Handle) -> Result<()> {
    hub.ready().await?;
    let mut said = BTreeMap::new();
    loop {
        let Some(held) = controls.upgrade() else {
            return Ok(());
        };
        held.finish_deletes(&mut said).await;
        drop(held);
        tokio::time::sleep(PAUSE).await;
    }
}
