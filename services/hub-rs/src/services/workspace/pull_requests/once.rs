//! Writes that speak for the user (a review, a merge): from the server
//! owner's own connection or their paired device with Full control only, one at a time for each pull request, and
//! each sent once. A request id seen before gets its first result back; when
//! the answer is lost the result says `uncertain` and nothing tries again.
use crate::runtime::Caller;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    future::Future,
    sync::{Arc, Mutex},
};

/// Results kept for repeated request ids.
const REMEMBERED: usize = 100;

/// Writes being sent, and what came of the last ones.
#[derive(Clone, Default)]
pub(crate) struct Once(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    /// URLs of the pull requests something is being sent to.
    sending: Vec<String>,
    done: VecDeque<(String, Value)>,
}

/// Whether `caller` is the person who owns this server: at their own
/// connection, or on a phone they paired with Full control, which the broker
/// names from its stored record for each call. The methods are in the
/// owner-only contract too; this holds even where that list is not consulted.
pub(crate) fn in_person(caller: &Caller, method: &str) -> Result<()> {
    let device = crate::auth::may_finish_pull_requests(method, caller.decider.as_deref());
    if !(caller.authenticated_host || device)
        || !caller.trusted
        || caller.scope != "operator"
        || caller.federated
        || !caller.plugin_id.is_empty()
        || caller.hub_service
    {
        bail!("{method} requires the server owner, or their paired device with Full control");
    }
    Ok(())
}

/// The full commit id a write is about.
pub(super) fn commit(text: &str) -> Result<String> {
    let commit = text.trim().to_ascii_lowercase();
    if !super::review::object_name(&commit) {
        bail!("commit must be a full commit id");
    }
    Ok(commit)
}

pub(super) fn uncertain(message: &str) -> Value {
    json!({"status": "uncertain", "message": message})
}

impl Once {
    /// Runs `work` for the pull request at `url`, unless `id` already ran.
    /// `busy` says what is under way when another one is.
    pub(super) async fn run(
        &self,
        id: &str,
        url: &str,
        busy: &str,
        work: impl Future<Output = Result<Value>> + Send + 'static,
    ) -> Result<Value> {
        let id = id.trim().to_owned();
        if id.is_empty() || id.len() > 100 {
            bail!("requestId is required");
        }
        let url = url.to_lowercase();
        {
            let mut state = self.0.lock().unwrap();
            if let Some((_, result)) = state.done.iter().find(|(known, _)| *known == id) {
                return Ok(result.clone());
            }
            if state.sending.contains(&url) {
                bail!("{busy}");
            }
            state.sending.push(url.clone());
        }
        // On its own task: a caller that goes away does not stop it half
        // way, nor lose the record of it.
        let once = self.clone();
        let task = tokio::spawn(async move {
            let _sending = Sending {
                once: once.clone(),
                url,
            };
            let result = work.await;
            if let Ok(result) = &result {
                let mut state = once.0.lock().unwrap();
                state.done.push_back((id, result.clone()));
                if state.done.len() > REMEMBERED {
                    state.done.pop_front();
                }
            }
            result
        });
        match task.await {
            Ok(result) => result,
            Err(error) => Ok(uncertain(&format!("the hub stopped sending it: {error}"))),
        }
    }

    /// What became of `id`: its result, `sending` while something is being
    /// sent to `url`, or `unknown` when it was refused, never came, or was
    /// before the hub last started.
    pub(super) fn outcome(&self, id: &str, url: &str) -> Result<Value> {
        let id = id.trim();
        if id.is_empty() {
            bail!("requestId is required");
        }
        let state = self.0.lock().unwrap();
        if let Some((_, result)) = state.done.iter().find(|(known, _)| known == id) {
            return Ok(result.clone());
        }
        let url = url.to_lowercase();
        let status = match state.sending.contains(&url) {
            true => "sending",
            false => "unknown",
        };
        Ok(json!({"status": status}))
    }

    #[cfg(test)]
    pub(super) fn begin(&self, url: &str) {
        self.0.lock().unwrap().sending.push(url.to_lowercase());
    }
}

/// Clears the in-flight mark whatever way the task ends.
struct Sending {
    once: Once,
    url: String,
}
impl Drop for Sending {
    fn drop(&mut self) {
        if let Ok(mut state) = self.once.0.lock() {
            state.sending.retain(|url| *url != self.url);
        }
    }
}
