//! `lookout.resume`: the Lookout picks an old thread back up when the user
//! asks. The thread keeps its session id, label, working directory,
//! Provider, model, access and parent (so its lineage stays whole) and its
//! whole history, and the user's next instruction is its next turn.
//!
//! A stopped thread is resumed through the ordinary launch path, never the
//! Lookout's: it gets no Lookout role, doctrine, environment or memory
//! switches, and never the Lookout as its parent. The resume must rejoin
//! the thread's own conversation (`SpawnCoordinator::spawn_rejoin`): where a
//! Provider would otherwise start a fresh one under the old id, the engine
//! refuses it, or ends the session with an error. An idle-stopped thread
//! resumes by itself on its next message, so it is sent the message the
//! normal way. A running thread is refused: `send_message` reaches it.
//!
//! A lineage the user had marked Done or set aside (Later) is restored
//! first, as the Lookout's own triage change with its reason; that change is
//! the event this logs (a `triaged` event marked by the Lookout). A launch
//! whose outcome is unknown (it timed out, or failed after the engine may
//! have started it) is answered as possibly starting, never as a refusal,
//! so the instruction is not sent twice.
use super::{Lookout, text_of};
use crate::{
    Caller, Handle,
    client::Client,
    services::launch::codex_access,
    services::{
        launch::agent_spawn::SpawnCoordinator,
        sessions::{
            message_queue::MAX_TEXT_BYTES,
            roster,
            row::SessionRow,
            session_open::idle_stopped,
            session_seen::{row_id, valid_id},
            session_triage,
        },
    },
};
use anyhow::{Result, anyhow, bail};
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Weak},
    time::Duration,
};
use workspacer_kernel::{SessionId, methods};

const METHOD: &str = "lookout.resume";

/// The reason shown on a lineage the resume brought back from Done or Later.
pub const RESTORE_REASON: &str = "Picked back up at your request";

/// Providers that can rejoin a recorded conversation. Claude's CLI refuses
/// an unknown `--resume` id; for the others the engine checks its record
/// before the launch and, for an ACP agent, ends the session rather than
/// start fresh when the agent cannot load it (`require_resume`).
pub const RESUMABLE: [&str; 5] = ["claude", "codex", "copilot", "antigravity", "acp"];

/// Providers whose rejoin finishes after the launch returns (the agent loads
/// its earlier session as it starts).
const LOADS_AFTER_LAUNCH: [&str; 2] = ["antigravity", "acp"];

/// How long a resume (a launch, or the message whose send resumes an
/// idle-stopped thread) is waited for before it is answered as possibly
/// still starting. Below the bus deadline for `lookout.resume`.
#[cfg(not(test))]
pub(crate) const RESUME_WAIT: Duration = Duration::from_secs(300);
#[cfg(test)]
pub(crate) const RESUME_WAIT: Duration = Duration::from_millis(300);

/// What the Lookout is told when the outcome is unknown.
pub const MAYBE_STARTING: &str = "It may still be starting: check it with get_conversation before sending the message again, and never send it twice.";

/// `lookout.resume` parameters: the thread and the user's next instruction
/// for it.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Resume {
    pub session_id: Option<String>,
    pub message: Option<String>,
    pub caller_session_id: Option<String>,
}

/// What this hub's launch record says about a session it launched.
#[derive(Clone, Debug, Default)]
pub(crate) struct Launched {
    pub provider: String,
    /// It was launched as the Lookout (an earlier one).
    pub lookout: bool,
    /// The launch generation, which a new launch replaces.
    pub generation: String,
}

/// Where a resume launches and sends (tests); else the spawn coordinator and
/// the bus.
pub(crate) trait Reviver: Send + Sync {
    /// This hub's launch record for `session`, if it launched it.
    fn launched(&self, session: &str) -> Option<Launched>;
    /// After a failed resume: whether the engine may have started it anyway
    /// (a new launch generation since `before` that reached the engine and
    /// was not definitely refused).
    fn maybe_started(&self, session: &str, before: Option<&str>) -> bool;
    /// Resume a stopped session with `params` (`resumeSessionId`, `message`
    /// and what the row supplies) as an ordinary launch that must rejoin its
    /// conversation: never the Lookout's role, never a fresh start.
    fn resume(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    /// Send `text` to `session` the way `sessions.sendMessage` does, as from
    /// `caller` (not the user's own message to the Lookout).
    fn send<'a>(
        &'a self,
        session: &'a str,
        text: &'a str,
        caller: &'a str,
    ) -> BoxFuture<'a, Result<Value>>;
}

struct HubReviver {
    coordinator: Arc<SpawnCoordinator>,
    hub: Handle,
}

impl Reviver for HubReviver {
    fn launched(&self, session: &str) -> Option<Launched> {
        self.coordinator
            .lifecycle
            .record(session)
            .filter(|record| !record.forgotten())
            .map(|record| Launched {
                provider: record.provider.clone(),
                lookout: record.metadata["lookout"] == true,
                generation: record.generation.clone(),
            })
    }

    fn maybe_started(&self, session: &str, before: Option<&str>) -> bool {
        self.coordinator
            .lifecycle
            .record(session)
            .is_some_and(|record| {
                Some(record.generation.as_str()) != before
                    && record.engine_attempted
                    && !record.definitive_rejection
            })
    }

    fn resume(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        // `spawn_rejoin`, never `spawn_lookout`: the thread is the user's,
        // and it continues its own conversation or fails.
        Box::pin(self.coordinator.spawn_rejoin(params))
    }

    fn send<'a>(
        &'a self,
        session: &'a str,
        text: &'a str,
        caller: &'a str,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            let client = Client::connect_service(&self.hub).await?;
            let sent = client
                .call_with_timeout(
                    methods::SESSIONS_SEND_MESSAGE,
                    json!({"sessionId": session, "text": text, "callerSessionId": caller}),
                    // Past the wait below: the wait answers first.
                    RESUME_WAIT + Duration::from_secs(30),
                )
                .await;
            client.close();
            sent
        })
    }
}

/// Whether a `sessions.sendMessage` error leaves the message possibly
/// delivered (its uncertain outcomes say so; a refusal does not).
fn send_uncertain(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}");
    [
        "check it before resending",
        "do not retry automatically",
        "outcome is unknown",
        "timed out",
        "timeout",
    ]
    .iter()
    .any(|sign| text.contains(sign))
}

/// The launch values a session this hub did not launch takes from its own
/// row: its Provider, working directory, transport, label and parent, and
/// its model and access as it ran, so a resume never falls back to the
/// config's defaults or widens what it may do. `Err` names what the row
/// does not say.
pub(crate) fn row_launch(row: &Value, provider: &str) -> std::result::Result<Value, String> {
    if provider == "acp" {
        return Err("its ACP agent is not recorded".into());
    }
    let mut spawn = json!({});
    for key in ["provider", "cwd", "transport", "label"] {
        // Nothing recorded it, so the config decides (as in `resume_params`).
        if key == "transport" && row["transport_assumed"] == true {
            continue;
        }
        if let Some(value) = row[key].as_str().filter(|v| !v.trim().is_empty()) {
            spawn[key] = json!(value);
        }
    }
    let selection = row
        .get("requested_selection")
        .or_else(|| row.get("requestedSelection"))
        .unwrap_or(&Value::Null);
    let model = text_of(row, &["requested_model", "requestedModel"])
        .or_else(|| text_of(selection, &["model"]))
        .ok_or("its model is not recorded")?;
    spawn["model"] = json!(model);
    if let Some(window) = selection
        .get("context_window")
        .or_else(|| selection.get("contextWindow"))
        .and_then(Value::as_u64)
        .filter(|w| *w > 0)
    {
        spawn["contextWindow"] = json!(window);
    }
    let status = row
        .get("status_line")
        .or_else(|| row.get("statusLine"))
        .unwrap_or(&Value::Null);
    if let Some(effort) = text_of(status, &["effort"]) {
        spawn["effort"] = json!(effort);
    }
    let mode = text_of(row, &["permission_mode", "permissionMode"])
        .ok_or("its permission mode is not recorded")?;
    let bypass = matches!(mode, "bypassPermissions" | "yolo");
    spawn["skipPermissions"] = json!(bypass);
    if matches!(provider, "claude" | "antigravity") && !matches!(mode, "yolo" | "ask") {
        spawn["permissionMode"] = json!(mode);
    }
    if let Ok(Some(level)) = codex_access::named(provider, mode) {
        spawn["permissionMode"] = json!(level.as_str());
    }
    if let Some(parent) = SessionRow::new(row)
        .parent()
        .filter(|p| valid_id(p) && Some(*p) != row_id(row))
    {
        spawn["parentSessionId"] = json!(parent);
    }
    Ok(spawn)
}

/// Clears an in-flight resume when the call ends, however it ends.
struct Flight<'a>(&'a Lookout, String);

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        self.0.resuming.lock().unwrap().remove(&self.1);
    }
}

impl Lookout {
    /// Let the Lookout resume threads through the hub's spawn coordinator.
    pub(crate) fn attach_launcher(&self, coordinator: Weak<SpawnCoordinator>) {
        let _ = self.launcher.set(coordinator);
    }

    /// Resume and send through `reviver` instead of the hub (tests).
    #[cfg(test)]
    pub(crate) fn set_reviver(&self, reviver: Arc<dyn Reviver>) {
        let _ = self.reviver.set(reviver);
    }

    fn reviver(&self) -> Option<Arc<dyn Reviver>> {
        if let Some(reviver) = self.reviver.get() {
            return Some(reviver.clone());
        }
        Some(Arc::new(HubReviver {
            coordinator: self.launcher.get()?.upgrade()?,
            hub: self.hub.clone()?,
        }))
    }

    /// The row this hub holds for `id`: the projection's, else the one the
    /// sidebar lists from the engine's history. `true` with a projection
    /// row (the engine runs it, or held it when it stopped).
    pub(super) fn session_row(&self, id: &str) -> Option<(Value, bool)> {
        if let Some(row) = self
            .rows
            .as_ref()
            .and_then(|rows| rows.read().unwrap().get(id).cloned())
        {
            return Some((row, true));
        }
        self.retained_rows()
            .into_iter()
            .find(|row| row_id(row) == Some(id))
            .map(|row| (row, false))
    }

    /// `lookout.resume`: pick a thread back up at the user's request and
    /// give it `message`, the user's next instruction, as its next turn.
    /// Returns `{sessionId, rootId, resumed, restored, delivered, note?}`;
    /// `resumed: null` with `uncertain: true` when it may still be starting.
    pub async fn resume(&self, caller: &Caller, params: Resume) -> Result<Value> {
        let record = self.require_lookout(caller, params.caller_session_id.as_deref(), METHOD)?;
        let id = params
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| anyhow!("{METHOD} requires {{ sessionId, message }}"))?;
        if id.starts_with("hub:") || id.contains(['/', '\\']) {
            bail!(
                "{METHOD}: a Peer's sessions are resumed on their own hub; ask its assistant with ask_peer_lookout"
            );
        }
        if !valid_id(id) {
            bail!("{METHOD}: invalid session id");
        }
        let message = params.message.as_deref().map(str::trim).unwrap_or("");
        if message.is_empty() {
            bail!("{METHOD} requires {{ message }}: the user's next instruction for the thread");
        }
        if message.len() > MAX_TEXT_BYTES {
            bail!("{METHOD}: message must be at most {MAX_TEXT_BYTES} bytes");
        }
        if id == record.session_id {
            bail!("{METHOD}: the Lookout does not resume its own session");
        }
        if self.was_lookout(id) {
            bail!("{METHOD}: {id} was an assistant's own session, not one of the user's threads");
        }
        let Some((row, resident)) = self.session_row(id) else {
            bail!("{METHOD}: no session {id} on this hub");
        };
        if row["lookout"] == true {
            bail!("{METHOD}: {id} was an assistant's own session, not one of the user's threads");
        }
        if SessionRow::new(&row).is_remote() {
            bail!(
                "{METHOD}: a Peer's sessions are resumed on their own hub; ask its assistant with ask_peer_lookout"
            );
        }
        // Without the sidebar's inputs it cannot tell a shell or an archived
        // session from a thread: refuse rather than guess.
        let view = self.fleet_view.get().cloned().unwrap_or_default();
        let (Some(roster), Some(archive)) = (view.roster.as_ref(), view.archive.as_ref()) else {
            bail!("{METHOD}: this hub cannot tell which sessions are threads the user keeps");
        };
        if roster.shells().contains(id) {
            bail!("{METHOD}: {id} is a terminal shell, not an agent thread");
        }
        if archive.get()["archived"].get(id).is_some() {
            bail!(
                "{METHOD}: {id} is archived; the user unarchives it in the sidebar before it can be picked back up"
            );
        }
        // Running (or starting): it takes a message as it is.
        if resident && !roster::ended(&row) {
            bail!("{METHOD}: {id} is still running; give it the message with send_message");
        }
        let reviver = self
            .reviver()
            .ok_or_else(|| anyhow!("{METHOD}: this hub cannot launch sessions"))?;
        let launched = reviver.launched(id);
        if launched.as_ref().is_some_and(|l| l.lookout) {
            bail!("{METHOD}: {id} was an assistant's own session, not one of the user's threads");
        }
        let provider = launched
            .as_ref()
            .map(|l| l.provider.clone())
            .filter(|p| !p.is_empty())
            .or_else(|| text_of(&row, &["provider"]).map(str::to_owned))
            .unwrap_or_default();
        let alternatives = "start a new session for the work with spawn_agent, or continue it in another Provider with respawn_with";
        if !RESUMABLE.contains(&provider.as_str()) {
            let named = if provider.is_empty() {
                "its Provider is unknown".to_owned()
            } else {
                format!("{provider} cannot resume a conversation")
            };
            bail!("{METHOD}: {id} cannot be picked back up ({named}); {alternatives}");
        }
        let idle = idle_stopped(&row);
        // The launch: the record supplies everything (parent, model and
        // access included); a session it did not launch, its own row.
        // Its message names the assistant, as one to a running session does
        // (a send below is attributed on its way).
        let attributed = format!(
            "{}{message}",
            super::super::fleet_messages::assistant_header(&record.session_id, &self.name())
        );
        let mut spawn = json!({"resumeSessionId": id, "message": attributed});
        if !idle && launched.is_none() {
            let from_row = row_launch(&row, &provider).map_err(|missing| {
                anyhow!(
                    "{METHOD}: {id} cannot be picked back up as it ran ({missing}); {alternatives}"
                )
            })?;
            for (key, value) in from_row.as_object().unwrap() {
                spawn[key] = value.clone();
            }
        }
        let root = {
            let walked = self
                .triage
                .get()
                .map_or_else(|| id.to_owned(), |t| t.root(id));
            self.state
                .lock()
                .unwrap()
                .lineage_root(id, &walked)
                .to_owned()
        };
        // One resume of a thread at a time.
        if !self.resuming.lock().unwrap().insert(id.to_owned()) {
            bail!("{METHOD}: {id} is already being picked back up");
        }
        let _flight = Flight(self, id.to_owned());
        // Restored first: whatever becomes of the launch, the user asked
        // for this thread, and a dropped call cannot skip it.
        let restored = self.restore_for_resume(&root, &record.session_id).await;
        let mut reply = json!({
            "sessionId": id,
            "rootId": root,
            "resumed": true,
            "restored": restored,
            "delivered": true,
        });
        let uncertain = |mut reply: Value, why: String| {
            reply["resumed"] = Value::Null;
            reply["delivered"] = Value::Null;
            reply["uncertain"] = json!(true);
            reply["note"] = json!(format!("{why} {MAYBE_STARTING}"));
            reply
        };
        if idle {
            // Its next message resumes it (`sessions.sendMessage`).
            match tokio::time::timeout(RESUME_WAIT, reviver.send(id, message, &record.session_id))
                .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(error)) if send_uncertain(&error) => {
                    return Ok(uncertain(
                        reply,
                        format!("The message's delivery is unknown ({error:#})."),
                    ));
                }
                Ok(Err(error)) => bail!("{METHOD}: could not send to {id}: {error:#}"),
                Err(_) => {
                    return Ok(uncertain(
                        reply,
                        "The thread did not answer in time.".to_owned(),
                    ));
                }
            }
            return Ok(reply);
        }
        let before = launched.as_ref().map(|l| l.generation.clone());
        match tokio::time::timeout(RESUME_WAIT, reviver.resume(spawn)).await {
            Ok(Ok(receipt)) => {
                if receipt["messageQueued"] != true {
                    reply["delivered"] = json!(false);
                    reply["note"] = json!(format!(
                        "The thread is running again but its first message was not confirmed. {MAYBE_STARTING}"
                    ));
                } else if LOADS_AFTER_LAUNCH.contains(&provider.as_str()) {
                    reply["note"] = json!(
                        "The agent loads its earlier conversation as it starts; if it cannot, the thread stops with an error instead of starting over. Check it with get_conversation before telling the user it is under way."
                    );
                }
                Ok(reply)
            }
            Ok(Err(error)) if reviver.maybe_started(id, before.as_deref()) => Ok(uncertain(
                reply,
                format!("The launch's outcome is unknown ({error:#})."),
            )),
            Ok(Err(error)) => bail!("{METHOD}: could not resume {id}: {error:#}"),
            // The launch carries on without this call (the coordinator owns
            // it): it may well come up.
            Err(_) => Ok(uncertain(
                reply,
                "The launch did not finish in time.".to_owned(),
            )),
        }
    }

    /// Bring `root` back from Done or Later, as the Lookout's triage change
    /// (`by` the Lookout `lookout`). Whether it changed anything.
    async fn restore_for_resume(&self, root: &str, lookout: &str) -> bool {
        let Some(triage) = self.triage.get().cloned() else {
            return false;
        };
        let document = triage.get();
        if document["done"].get(root).is_none() && document["later"].get(root).is_none() {
            return false;
        }
        let (root, lookout) = (root.to_owned(), lookout.to_owned());
        // The triage write persists: off the async runtime.
        let restored = tokio::task::spawn_blocking(move || {
            triage.restore_by(
                session_triage::Target {
                    session_id: Some(SessionId::new(root.clone())),
                    if_version: None,
                },
                session_triage::By {
                    session: Some(&lookout),
                    reason: Some(RESTORE_REASON),
                },
            )
        })
        .await;
        match restored {
            Ok(Ok((_, changed))) => changed,
            Ok(Err(error)) => {
                tracing::warn!("lookout: could not restore a resumed lineage: {error:#}");
                false
            }
            Err(error) => {
                tracing::warn!("lookout: could not restore a resumed lineage: {error}");
                false
            }
        }
    }
}
