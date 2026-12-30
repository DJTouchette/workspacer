//! The Launch context's part of the controller loop: the model catalog,
//! installed provider CLIs, spawns and handoffs.
use anyhow::{Result, anyhow};
use futures_util::future::{AbortHandle, Abortable};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::controller::*;
use crate::kernel::{Provider, SessionId, SessionMode, Transport, methods};
use crate::launch::state::SpawnReceipt;
use crate::launch::{Catalog, CatalogKey, LaunchProvider, absolute_directory, parse_models};
use crate::requests::{ContextRequest, Policy};
use crate::sessions::session::Session;
use crate::wire::dto::launch::Spawned;
use crate::wire::dto::session::SessionPatch;

/// A successor launch's handoff: whose work it continues and its brief.
pub(crate) struct HandoffSpawn {
    pub(crate) source: SessionId,
    pub(crate) brief: crate::launch::handoff::Written,
    /// A provider switch: the takeover message went with the launch, and
    /// the source's agent ends once the successor is up.
    pub(crate) switch: bool,
}

/// A resume shown before the hub answered: the stopped row reading
/// Starting and the user's message as an unechoed bubble.
pub(crate) struct ResumeShown {
    /// The launch's number, which its bubble carries too.
    pub(crate) number: u64,
    pub(crate) session: SessionId,
    /// The row as it was: a refusal puts it back while the row still reads
    /// Starting (a snapshot that moved it on meanwhile is newer).
    pub(crate) before: Session,
}

/// A new session shown before the hub answered: a Starting row under the
/// id this client proposed (`launch.spawn {sessionId}`), selected, with the
/// first message as an unechoed bubble. Nothing is read or subscribed for
/// it until the receipt says the session exists.
pub(crate) struct LaunchShown {
    /// The launch's number, which its bubble carries too.
    pub(crate) number: u64,
    pub(crate) session: SessionId,
    /// What was open before, to go back to if the launch is refused.
    pub(crate) previous: Option<SessionId>,
    /// How many ids have been proposed for this launch.
    pub(crate) proposals: u8,
}

/// A fresh id (a session's, or a message's) in the one form a hub accepts
/// from a client: a version 4 UUID, lowercase and hyphenated. `None` without
/// randomness (what it was for then goes out with none, as it always did).
pub(crate) fn mint_uuid() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).ok()?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = |part: &[u8]| part.iter().map(|b| format!("{b:02x}")).collect::<String>();
    Some(format!(
        "{}-{}-{}-{}-{}",
        hex(&bytes[..4]),
        hex(&bytes[4..6]),
        hex(&bytes[6..8]),
        hex(&bytes[8..10]),
        hex(&bytes[10..])
    ))
}

impl ControllerLoop {
    /// A seed or a session just said what an alias means ("Opus" → "Opus
    /// 5.5"): rename the cached Claude catalogs so the model menus rebuild.
    /// Everything else names models as it draws.
    pub(crate) fn rename_aliases(&mut self) {
        let generation = crate::launch::model_catalog::alias_versions_generation();
        if generation == self.alias_generation {
            return;
        }
        self.alias_generation = generation;
        let claude = |catalog: &&mut Catalog| catalog.key.provider.is_claude();
        for catalog in self.catalogs.values_mut().filter(claude) {
            crate::launch::relabel_claude_models(&mut catalog.models);
        }
        if self.view.launch.catalog.key.provider.is_claude() {
            crate::launch::relabel_claude_models(&mut self.view.launch.catalog.models);
        }
        let claude_slot = crate::launch::account_slot("");
        let accounts = format!("{claude_slot}@");
        for (slot, models) in &mut self.view.launch.known {
            if *slot == claude_slot || slot.starts_with(&accounts) {
                crate::launch::relabel_claude_models(models);
            }
        }
    }

    /// The hub's launch profiles were read: when another account is the
    /// default now, the list held for "the default account" is not its.
    pub(crate) fn default_account_read(&mut self) {
        let profiles = self.view.shell.claude_profiles.value.as_deref();
        let Some(id) = profiles
            .and_then(|p| p.default_profile())
            .map(|p| p.id.clone())
        else {
            return;
        };
        let before = self.default_account.replace(id.clone());
        if before.is_none_or(|before| before == id) {
            return;
        }
        self.catalogs.remove(&(Provider::Claude, String::new()));
        self.view
            .launch
            .known
            .remove(&crate::launch::account_slot(""));
        let key = &self.view.launch.catalog.key;
        if key.provider.is_claude() && key.agent.is_empty() {
            let key = key.clone();
            self.view.launch.catalog = Catalog::default();
            self.load_models(key, true);
        }
        self.dirty = true;
    }

    /// Load each catalog not yet known or loading, beside whatever New Agent
    /// is showing: the model menu lists every harness's models.
    pub(crate) fn prefetch_models(&mut self, keys: Vec<CatalogKey>) {
        if !self.view.shell.connected {
            return;
        }
        for key in keys {
            let acp = key.provider == Provider::Acp && !key.agent.is_empty();
            if !key.provider.launchable() && !acp {
                continue;
            }
            let slot = (key.provider.clone(), key.agent.clone());
            if self.catalogs.contains_key(&slot) || !self.prefetching.insert(slot) {
                continue;
            }
            let backend = self.backend.clone();
            let epoch = self.epoch;
            self.push_in_flight(Box::pin(async move {
                let result = backend
                    .models(&key)
                    .await
                    .and_then(|value| parse_models(&key.provider, value));
                Completion::Prefetched(epoch, key, result)
            }));
        }
    }

    /// A background catalog arrived. A failure is quiet: the menu offers
    /// that harness's default and a custom ID, and New Agent's own load
    /// reports the error when the harness is chosen.
    pub(crate) fn prefetched(
        &mut self,
        epoch: u64,
        key: CatalogKey,
        result: Result<Vec<crate::launch::ModelChoice>>,
    ) -> bool {
        if epoch != self.epoch {
            return false;
        }
        let slot = (key.provider.clone(), key.agent.clone());
        self.prefetching.remove(&slot);
        let Ok(mut models) = result else {
            return false;
        };
        if models.is_empty() || self.catalogs.contains_key(&slot) {
            return false;
        }
        if key.provider.is_claude() {
            crate::launch::relabel_claude_models(&mut models);
        }
        self.view
            .launch
            .known
            .insert(key.known_slot(), models.clone());
        self.catalogs.insert(
            slot,
            Catalog {
                key,
                loading: false,
                models,
                error: None,
            },
        );
        self.dirty = true;
        true
    }

    /// Read the Claude catalog once per connect, whatever screen is open:
    /// its labels carry the hub's guess at each alias's version, so names
    /// read "Opus 5.5" from the start instead of after the first report.
    pub(crate) fn fetch_model_seed(&mut self) {
        let backend = self.backend.clone();
        let epoch = self.epoch;
        self.push_in_flight(Box::pin(async move {
            let key = CatalogKey {
                provider: Provider::Claude,
                cwd: String::new(),
                agent: String::new(),
            };
            let result = backend
                .models(&key)
                .await
                .and_then(|value| crate::launch::claude_alias_guesses(&value));
            Completion::ModelSeed(epoch, result)
        }));
    }

    pub(crate) fn load_models(&mut self, key: CatalogKey, refresh: bool) {
        // An ACP catalog is one configured agent's: no agent, no request.
        let acp = key.provider == Provider::Acp && !key.agent.is_empty();
        if !key.provider.launchable() && !acp {
            return;
        }
        if self.view.launch.catalog.key != key {
            if let Some(abort) = self.catalog_abort.take() {
                abort.abort();
            }
            self.catalog_number += 1;
            self.view.launch.catalog = match self
                .catalogs
                .get(&(key.provider.clone(), key.agent.clone()))
            {
                Some(known) => Catalog {
                    key: key.clone(),
                    loading: false,
                    ..known.clone()
                },
                None => Catalog {
                    key: key.clone(),
                    ..Default::default()
                },
            };
            self.dirty = true;
        }
        // A reused list must not hide an unusable folder: the form still has
        // to say it is wrong instead of offering models for it.
        if !key.provider.is_claude() && !key.cwd.is_empty() && !absolute_directory(&key.cwd) {
            self.view.launch.catalog.error =
                Some("Enter an absolute project directory to load models.".into());
            self.view.launch.catalog.loading = false;
            self.dirty = true;
            return;
        }
        if self.view.launch.catalog.loading
            || (!refresh
                && self.view.launch.catalog.error.is_none()
                && !self.view.launch.catalog.models.is_empty())
        {
            return;
        }
        self.catalog_number += 1;
        if let Some(abort) = self.catalog_abort.take() {
            abort.abort();
        }
        self.view.launch.catalog.error = None;
        self.dirty = true;
        if !self.view.shell.connected
            || (!key.provider.is_claude() && !key.cwd.is_empty() && !absolute_directory(&key.cwd))
        {
            self.view.launch.catalog.loading = false;
            self.view.launch.catalog.error = Some(
                if !self.view.shell.connected {
                    "Connect to the hub to load models."
                } else {
                    "Enter an absolute project directory to load models."
                }
                .into(),
            );
            return;
        }
        self.view.launch.catalog.loading = true;
        let backend = self.backend.clone();
        let epoch = self.epoch;
        let number = self.catalog_number;
        let (abort, registration) = AbortHandle::new_pair();
        self.catalog_abort = Some(abort);
        self.push_in_flight(Box::pin(async move {
            let result = Abortable::new(backend.models(&key), registration)
                .await
                .unwrap_or_else(|_| Err(anyhow!("Model query superseded")))
                .and_then(|value| parse_models(&key.provider, value));
            Completion::Models(epoch, number, result)
        }));
    }

    pub(crate) fn fetch_installed(&mut self) {
        if !self.view.shell.connected || self.installed_pending {
            return;
        }
        self.installed_pending = true;
        self.last_installed = Instant::now();
        let backend = self.backend.clone();
        let epoch = self.epoch;
        self.push_in_flight(Box::pin(async move {
            Completion::Installed(
                epoch,
                backend.call(methods::LAUNCH_PROVIDERS, json!({})).await,
            )
        }));
    }

    pub(crate) async fn create(&mut self, request: NewSession) {
        if self.view.launch.creating {
            return;
        }
        self.action_number += 1;
        let number = self.action_number;
        let params = request.params().and_then(|params| {
            anyhow::ensure!(
                self.view.shell.connected,
                "Hub disconnected; session was not created"
            );
            anyhow::ensure!(
                self.view.launch.handoff.is_none(),
                "A handoff is preparing a new session; start this one when it finishes"
            );
            Ok(params)
        });
        match params {
            Err(error) => {
                self.view.launch.spawn_receipt = Some(SpawnReceipt {
                    number,
                    session: None,
                    error: Some(error.to_string()),
                    unsent_message: None,
                });
            }
            Ok(mut params) => {
                // A resume answers what was said of the session before it
                // (a send refused as ended, say): that notice is done.
                if request.resume_session_id.is_some() {
                    self.view.shell.notice.clear();
                }
                self.view.launch.creating = true;
                self.view.launch.resuming =
                    request.resume_session_id.as_deref().map(SessionId::from);
                // A resume of the session held warm adopts it at the hub.
                self.prewarm_launched(request.resume_session_id.as_deref());
                if let Some(uuid) = params["message"].is_string().then(mint_uuid) {
                    params["messageUuid"] = json!(uuid);
                }
                if let Some(id) = request.resume_session_id.as_deref() {
                    self.resume_out(number, &id.into(), request.message.trim());
                }
                self.show_resume(number, &request);
                let shown = self.show_launch(number, &request).await;
                if let Some(id) = &shown {
                    params["sessionId"] = json!(id.as_str());
                }
                if request.resume_session_id.is_none() && !request.message.trim().is_empty() {
                    // Named by the receipt where nothing was shown.
                    let id = shown.unwrap_or_default();
                    self.launch_out(number, &id, request.message.trim());
                }
                self.spawn(number, request, params);
            }
        }
        self.dirty = true;
        // Whatever this showed (a refusal, or a resume under way) answers
        // the user's own action.
        self.urgent = true;
    }

    fn spawn(&mut self, number: u64, request: NewSession, params: Value) {
        let backend = self.backend.clone();
        self.push_in_flight(Box::pin(async move {
            let result = backend.spawn(params).await;
            Completion::Spawn(number, request, None, result)
        }));
    }

    /// Show a new session before the hub answers: this client proposes its
    /// id, so the thread can open at once with a Starting row and the first
    /// message as the user's own bubble. `spawned` confirms it, moves it to
    /// the id the hub used instead, or takes it back.
    ///
    /// Never for a resume (it keeps its id), nor for a launch that carries
    /// on from another session: that one may be forwarded to the machine
    /// the session is on, which mints its own id.
    async fn show_launch(&mut self, number: u64, request: &NewSession) -> Option<SessionId> {
        if request.resume_session_id.is_some()
            || request
                .continues_from
                .as_deref()
                .is_some_and(|source| !source.trim().is_empty())
        {
            return None;
        }
        let id = SessionId::from(mint_uuid()?.as_str());
        // Only what the hub reports at work while this one is shown counts.
        self.seen_at_work.clear();
        self.launch_shown = Some(LaunchShown {
            number,
            session: id.clone(),
            previous: self.view.sessions.selected.clone(),
            proposals: 1,
        });
        self.place_launch(&id, number, request);
        self.open_launch(&id).await;
        Some(id)
    }

    /// The Starting row and first-message bubble of a launch shown early.
    fn place_launch(&mut self, id: &SessionId, number: u64, request: &NewSession) {
        let row = SessionPatch {
            session_id: Some(id.clone()),
            cwd: Some(request.cwd.trim().into()),
            label: Some(request.label.trim().to_owned()),
            transport: Some(Transport::Stream),
            mode: Some(SessionMode::Unknown),
            starting: Some(true),
            provider: Some(request.provider.clone()),
            // What it will run, Provider default included, so the row does
            // not read as the bare provider until the hub names its model.
            model: Some(crate::launch::launch_model(
                request,
                &self.view.launch.catalog,
                self.view.shell.claude_profiles.value.as_deref(),
            )),
            ..Default::default()
        };
        self.upsert_patch(&row);
        // A roster read that does not list it yet must not drop it.
        self.keep_created_row(row);
        let text = request.message.trim();
        let pending = &mut self.view.sessions.pending_messages;
        pending.retain(|p| !(p.launch && p.number == number));
        if !text.is_empty() && pending.iter().filter(|p| !p.unconfirmed).count() < 32 {
            pending.push(crate::sessions::state::PendingMessage {
                number,
                session: id.clone(),
                text: text.to_owned(),
                steered: false,
                now: false,
                queued: false,
                accepted: false,
                uuid: None,
                before: None,
                launch: true,
                up: false,
                after_roster: None,
                listed: false,
                resumed: false,
                doubt: None,
                unconfirmed: false,
                taken_at: None,
                shown_at: std::time::Instant::now(),
            });
        }
    }

    /// Open a launch shown early: selected, with nothing to load.
    async fn open_launch(&mut self, id: &SessionId) {
        self.view.launch.shown = Some(id.clone());
        self.view.launch.shown_number = self.launch_shown.as_ref().map_or(0, |shown| shown.number);
        self.select(Some(id.clone())).await;
        self.view.conversation.loading = false;
    }

    /// Whether `id` is a launch shown ahead of its receipt: the hub may not
    /// know the session yet, so nothing is read or subscribed for it.
    pub(crate) fn launching(&self, id: &SessionId) -> bool {
        self.launches_shown().any(|shown| &shown.session == id)
    }

    /// Every launch shown ahead of its receipt.
    pub(crate) fn launches_shown(&self) -> impl Iterator<Item = &LaunchShown> {
        self.launch_shown.iter().chain(self.background.values())
    }

    /// `launch.progress`: the hub is running a setup command in a new
    /// session's worktree. That can take minutes, so the launch goes on in
    /// the background from here: its session is shown as setting up, and
    /// this window (its form, its screens, the next launch) is free. The
    /// receipt it gets now says only that it is under way; `spawned` settles
    /// it later through [`crate::launch::LaunchState::late`].
    pub(crate) fn launch_progress(&mut self, data: &Value) {
        let Some(id) = crate::wire::dto::session::named_session(data) else {
            return;
        };
        let Some(command) = data["command"]
            .as_str()
            .filter(|_| data["stage"] == "setup")
        else {
            return;
        };
        if !self.launching(&id) {
            return;
        }
        let step = crate::launch::state::SetupStep {
            command: command.to_owned(),
            index: data["index"].as_u64().unwrap_or(0),
            total: data["total"].as_u64().unwrap_or(0),
        };
        self.view.launch.setting_up.insert(id.clone(), step);
        if let Some(shown) = self.launch_shown.take_if(|shown| shown.session == id) {
            self.view.launch.creating = false;
            self.view.launch.shown = None;
            self.view.shell.notice.clear();
            self.view.launch.spawn_receipt = Some(SpawnReceipt {
                number: shown.number,
                session: Some(id),
                error: None,
                unsent_message: None,
            });
            self.background.insert(shown.number, shown);
            self.urgent = true;
        }
        self.dirty = true;
    }

    /// Say how a launch left to the background ended.
    fn settle_background(
        &mut self,
        number: u64,
        shown: &LaunchShown,
        request: &NewSession,
        error: Option<String>,
        unsent_message: Option<String>,
    ) {
        const KEPT: usize = 8;
        let late = &mut self.view.launch.late;
        late.push(crate::launch::state::LateLaunch {
            number,
            session: shown.session.clone(),
            error,
            unsent_message,
            cwd: request.cwd.clone(),
            label: request.label.clone(),
        });
        if late.len() > KEPT {
            late.remove(0);
        }
    }

    /// Settle a request about a launch shown ahead of its receipt without
    /// sending it: a change the user asked for (`asked`) as refused, a read
    /// as still starting (made later by [`Self::replay_starting_reads`]).
    /// A slot whose own write or queued request is still on its way keeps
    /// it: the refusal would hide that one's answer (it settles by number),
    /// so it is said in the notice instead.
    pub(crate) fn settle_starting(&mut self, request: ContextRequest, asked: bool) {
        let key = request.key();
        self.action_number += 1;
        self.note_refused_end(&request, STILL_STARTING);
        let busy = self.view.slot(key).is_some_and(|slot| {
            slot.status().is_some_and(|status| status.loading)
                && slot
                    .request()
                    .is_some_and(|before| before.never_superseded() || before.queued())
        });
        self.dirty = true;
        if busy {
            if asked {
                self.view.shell.notice = STILL_STARTING.into();
            } else {
                // Not shown in the slot, but still made once the session is
                // real and that write has settled, unless the slot is asked
                // something else meanwhile.
                let behind = self
                    .view
                    .slot(key)
                    .and_then(|slot| slot.status())
                    .map(|s| s.number);
                self.starting_reads.insert(key, (request, behind));
            }
            return;
        }
        // A read on its way for another session gives way, as it would to
        // any newer read of its slot.
        if let Some(abort) = self.request_aborts.remove(key) {
            abort.abort();
        }
        let number = self.action_number;
        let error = if asked {
            STILL_STARTING
        } else {
            self.starting_reads.insert(key, (request.clone(), None));
            STILL_STARTING_READ
        };
        if let Some(slot) = self.view.slot_mut(key) {
            slot.finish(number, request, &Value::Null, Some(error.into()));
        }
    }

    /// An end that was refused here has its receipt too, under the latest
    /// number.
    pub(crate) fn note_refused_end(&mut self, request: &ContextRequest, error: &str) {
        use crate::sessions::requests::Request::EndSession;
        if let ContextRequest::Sessions(EndSession { session, .. }) = request {
            let number = self.action_number;
            self.view.sessions.note_end(number, session, Some(error));
        }
    }

    /// The launch shown early has its answer. Confirmed under the id shown
    /// (`confirmed`), the reads asked meanwhile are made now; otherwise
    /// they are about no session, and their slots let go of the "still
    /// starting" they hold. A slot that has since been asked something
    /// else keeps that; one the receipt's switch emptied is read again.
    /// A read that cannot be made now (this hub does not offer it, the
    /// connection dropped) lets go of the slot too: it never stays "still
    /// starting". One whose slot was busy with a write when it was asked
    /// is made once that write settles (now, if it has), unless the slot
    /// has been asked something else since.
    fn replay_starting_reads(&mut self, shown: &SessionId, confirmed: bool) {
        // Another launch still out keeps the reads asked about it.
        let others: Vec<SessionId> = self
            .launches_shown()
            .map(|other| other.session.clone())
            .filter(|other| other != shown)
            .collect();
        for (key, (read, behind)) in std::mem::take(&mut self.starting_reads) {
            if others
                .iter()
                .any(|id| read.sessions().contains(&id.as_str()))
            {
                self.starting_reads.insert(key, (read, behind));
                continue;
            }
            if let Some(write) = behind {
                let status = self.view.slot(key).and_then(|slot| slot.status());
                let Some(status) = status.filter(|status| status.number == write) else {
                    continue;
                };
                if !confirmed || !read.sessions().contains(&shown.as_str()) {
                    continue;
                }
                if status.loading {
                    self.after_write.insert(key, (read, write));
                } else {
                    self.request(read);
                }
                continue;
            }
            let starting = |this: &Self| {
                this.view
                    .slot(key)
                    .and_then(|slot| slot.status())
                    .is_some_and(|status| status.error == Some(STILL_STARTING_READ))
            };
            let current = starting(self)
                || self
                    .view
                    .slot(key)
                    .is_some_and(|slot| slot.status().is_none());
            if !current {
                continue;
            }
            if confirmed && read.sessions().contains(&shown.as_str()) {
                self.request(read);
            }
            if starting(self)
                && let Some(slot) = self.view.slot_mut(key)
            {
                slot.clear();
            }
        }
    }

    /// Take back a launch shown early: its row and bubble go, and what was
    /// open before it is open again.
    async fn unshow_launch(&mut self, shown: &LaunchShown) {
        if self.view.launch.shown.as_ref() == Some(&shown.session) {
            self.view.launch.shown = None;
            // What was seen at work while it was shown named no launch.
            self.seen_at_work.clear();
        }
        self.replay_starting_reads(&shown.session, false);
        self.sessions.remove(&shown.session);
        self.fleet_dirty = true;
        self.view
            .sessions
            .pending_messages
            .retain(|p| p.session != shown.session);
        self.created_rows
            .retain(|row| row.id() != Some(&shown.session));
        if self.view.sessions.selected.as_ref() == Some(&shown.session) {
            let back = shown
                .previous
                .clone()
                .filter(|id| self.sessions.contains_key(id));
            self.select(back).await;
        }
    }

    /// The hub refused the id proposed for a launch, not the launch: send it
    /// again under another id, or (a hub that takes no proposals) with none,
    /// as launches always went. Says whether it was sent again.
    async fn repropose(
        &mut self,
        shown: LaunchShown,
        request: &NewSession,
        error: &anyhow::Error,
    ) -> Option<LaunchShown> {
        let refusal = error.to_string();
        if !refusal.contains("sessionId") || !self.view.shell.connected {
            return Some(shown);
        }
        let Ok(mut params) = request.params() else {
            return Some(shown);
        };
        let number = shown.number;
        self.unshow_launch(&shown).await;
        let again = (refusal.contains("already in use") && shown.proposals < 3)
            .then(mint_uuid)
            .flatten();
        if let Some(id) = again {
            let id = SessionId::from(id.as_str());
            params["sessionId"] = json!(id.as_str());
            self.launch_shown = Some(LaunchShown {
                number,
                session: id.clone(),
                previous: shown.previous,
                proposals: shown.proposals + 1,
            });
            self.place_launch(&id, number, request);
            self.open_launch(&id).await;
        }
        if let Some(uuid) = params["message"].is_string().then(mint_uuid) {
            params["messageUuid"] = json!(uuid);
        }
        self.view.launch.creating = true;
        self.spawn(number, request.clone(), params);
        None
    }

    /// Show a resume of the open conversation as under way before the hub
    /// answers: its stopped row reads Starting, and its message waits under
    /// the transcript as the user's own bubble. `spawned` confirms or takes
    /// both back. A resume of a session that is not the one on screen has no
    /// transcript to anchor a bubble to, and shows only on its receipt.
    fn show_resume(&mut self, number: u64, request: &NewSession) {
        let Some(id) = request.resume_session_id.as_deref().map(SessionId::from) else {
            return;
        };
        if self.view.sessions.selected.as_ref() != Some(&id)
            || self.view.sessions.child.is_some()
            || self.view.conversation.loading
        {
            return;
        }
        let Some(before) = self.sessions.get(&id).filter(|s| s.stopped()).cloned() else {
            return;
        };
        self.upsert_patch(&SessionPatch {
            session_id: Some(id.clone()),
            mode: Some(SessionMode::Unknown),
            starting: Some(true),
            ..Default::default()
        });
        // One launch at a time speaks for a session: an earlier launch's
        // bubble still waiting here would take this message's echo.
        self.view
            .sessions
            .pending_messages
            .retain(|p| !(p.launch && p.session == id));
        let text = request.message.trim();
        if !text.is_empty() && self.view.sessions.waiting_messages() < 32 {
            let rows = &self.view.conversation.transcript.rows;
            let before = rows
                .iter()
                .rposition(|r| r.role == "You")
                .and_then(|ix| crate::conversation::reading::Anchor::at(rows, ix));
            self.view
                .sessions
                .pending_messages
                .push(crate::sessions::state::PendingMessage {
                    number,
                    session: id.clone(),
                    text: text.to_owned(),
                    steered: false,
                    now: false,
                    queued: false,
                    accepted: false,
                    uuid: None,
                    before,
                    launch: true,
                    up: false,
                    after_roster: None,
                    listed: false,
                    resumed: true,
                    doubt: None,
                    unconfirmed: false,
                    taken_at: None,
                    shown_at: std::time::Instant::now(),
                });
        }
        self.resume_shown = Some(ResumeShown {
            number,
            session: id,
            before,
        });
    }

    /// A send that resumed its stopped session is that launch's first message
    /// from here on: its bubble and the session read Starting until the first
    /// turn, as when this client resumes it.
    pub(crate) fn send_resumed(&mut self, number: u64, session: &SessionId, text: &str) {
        let pending = &mut self.view.sessions.pending_messages;
        if let Some(shown) = pending.iter_mut().find(|p| p.number == number) {
            shown.launch = true;
            self.settle_launch_message(number, Some((session, text)), true);
        }
    }

    /// Settle what a launch showed of its first message: delivered with the
    /// launch, it waits as an accepted bubble for the transcript's echo
    /// (shown now for a new session, whose id only the receipt names);
    /// undelivered or refused, the bubble goes and the text returns as a
    /// draft or stays in the form.
    /// `resumed`: the launch resumed a stopped session.
    fn settle_launch_message(
        &mut self,
        number: u64,
        delivered: Option<(&SessionId, &str)>,
        resumed: bool,
    ) {
        let roster_reads = self.fleet_reads;
        let pending = &mut self.view.sessions.pending_messages;
        match delivered {
            None => pending.retain(|p| !(p.launch && p.number == number)),
            Some((id, text)) => {
                let taken = crate::sessions::session_controller::LaunchTaken::now(
                    self.view.sessions.unseen_set(),
                    id.as_str(),
                );
                self.launch_taken.insert(number, taken);
                let pending = &mut self.view.sessions.pending_messages;
                // As in `show_resume`: an earlier launch's bubble for this
                // session would take this message's echo.
                pending.retain(|p| !(p.launch && p.session == *id && p.number != number));
                if let Some(shown) = pending.iter_mut().find(|p| p.launch && p.number == number) {
                    shown.accepted = true;
                    shown.after_roster = Some(roster_reads);
                    shown.taken_at = Some(std::time::Instant::now());
                    shown.resumed = resumed;
                } else if pending.iter().filter(|p| !p.unconfirmed).count() < 32 {
                    pending.push(crate::sessions::state::PendingMessage {
                        number,
                        session: id.clone(),
                        text: text.to_owned(),
                        steered: false,
                        now: false,
                        queued: false,
                        accepted: true,
                        uuid: None,
                        before: None,
                        launch: true,
                        up: false,
                        after_roster: Some(roster_reads),
                        listed: false,
                        resumed,
                        doubt: None,
                        unconfirmed: false,
                        taken_at: Some(std::time::Instant::now()),
                        shown_at: std::time::Instant::now(),
                    });
                }
            }
        }
    }

    /// Start a handoff: the brief first, then (in `complete`) the successor.
    /// One at a time and never beside a launch, so a repeated click or a
    /// second window cannot start a second successor.
    pub(crate) fn handoff(&mut self, request: crate::launch::handoff::Request) {
        self.action_number += 1;
        let number = self.action_number;
        // Refused with a receipt rather than dropped, so the asking window
        // never waits on a handoff that will not happen. The running one
        // keeps its progress (`finish_handoff` matches by number).
        let checked = if self.view.launch.handoff.is_some() || self.view.launch.creating {
            Err(anyhow!(
                "Another handoff or launch is already in progress; nothing new was started"
            ))
        } else if !self.view.shell.connected {
            Err(anyhow!("Hub disconnected; nothing was started"))
        } else {
            match self.sessions.get(&request.source) {
                Some(source) => request.validate(source),
                None => Err(anyhow!(
                    "The session is no longer listed; nothing was started"
                )),
            }
        };
        if let Err(error) = checked {
            self.finish_handoff(
                number,
                (&request.source, &request.successor.provider),
                None,
                None,
                Some(error.to_string()),
            );
            return;
        }
        self.view.launch.handoff = Some(crate::launch::handoff::Progress {
            number,
            source: request.source.clone(),
            provider: request.successor.provider.clone(),
            stage: crate::launch::handoff::Stage::Brief(request.brief),
        });
        // One conversation runs one agent: a source still at work ends before
        // its successor starts, so the two never edit the folder at once. One
        // at its prompt ends after (see `spawned`), so a launch that fails
        // costs nothing.
        let end_first = request.switch
            && self
                .sessions
                .get(&request.source)
                .is_some_and(|source| !source.stopped() && !source.at_prompt());
        let backend = self.backend.clone();
        self.push_in_flight(Box::pin(async move {
            let (id, brief) = (request.source.as_str(), request.brief);
            let result = if end_first {
                backend.handoff_brief_ending_source(id, brief).await
            } else {
                backend.handoff_brief(id, brief).await
            };
            Completion::HandoffBrief(number, request, result)
        }));
        self.dirty = true;
    }

    pub(crate) fn finish_handoff(
        &mut self,
        number: u64,
        (source, provider): (&SessionId, &Provider),
        successor: Option<SessionId>,
        brief: Option<crate::launch::handoff::Written>,
        error: Option<String>,
    ) {
        if self
            .view
            .launch
            .handoff
            .as_ref()
            .is_some_and(|p| p.number == number)
        {
            self.view.launch.handoff = None;
        }
        let receipt = crate::launch::handoff::HandoffReceipt {
            number,
            source: source.clone(),
            provider: provider.clone(),
            successor,
            brief,
            error,
            switched: false,
        };
        self.view.shell.notice = receipt.summary();
        self.view.launch.handoff_receipt = Some(receipt);
        self.dirty = true;
    }

    pub(crate) fn models_loaded(
        &mut self,
        epoch: u64,
        number: u64,
        result: Result<Vec<crate::launch::ModelChoice>>,
    ) -> bool {
        if epoch != self.epoch || number != self.catalog_number {
            return false;
        }
        self.view.launch.catalog.loading = false;
        match result {
            Ok(models) if !models.is_empty() => {
                self.view.launch.catalog.models = models;
                self.view.launch.catalog.error = None;
                let key = &self.view.launch.catalog.key;
                self.view
                    .launch
                    .known
                    .insert(key.known_slot(), self.view.launch.catalog.models.clone());
                self.catalogs.insert(
                    (key.provider.clone(), key.agent.clone()),
                    self.view.launch.catalog.clone(),
                );
            }
            Ok(_) => {
                self.view.launch.catalog.error = Some(
                    "No models returned. Use the provider default, enter a custom model, or retry."
                        .into(),
                )
            }
            Err(error) => {
                self.view.launch.catalog.error = Some(format!("Could not load models: {error}"))
            }
        }
        true
    }

    /// Only the hub still connected seeds the alias versions; a late
    /// answer from one this client has left is dropped. Publishing
    /// renames what the view caches. The list itself is the New Agent
    /// menu's to load.
    pub(crate) fn model_seed_loaded(
        &mut self,
        epoch: u64,
        result: Result<Vec<(String, String)>>,
    ) -> bool {
        if epoch == self.epoch
            && let Ok(guesses) = result
        {
            crate::launch::apply_alias_guesses(&guesses);
            self.dirty = true;
        }
        true
    }

    pub(crate) async fn handoff_brief_written(
        &mut self,
        number: u64,
        request: crate::launch::handoff::Request,
        result: Result<Value>,
    ) -> bool {
        if self
            .view
            .launch
            .handoff
            .as_ref()
            .is_none_or(|p| p.number != number)
        {
            return false;
        }
        let brief =
            match result.and_then(|reply| crate::launch::handoff::written(&reply, request.brief)) {
                Ok(brief) => brief,
                Err(error) => {
                    self.finish_handoff(
                        number,
                        (&request.source, &request.successor.provider),
                        None,
                        None,
                        Some(error.to_string()),
                    );
                    return false;
                }
            };
        // A switch sends the takeover message itself: the conversation goes
        // straight on in the new provider.
        let mut request = request;
        if request.switch {
            request.successor.message = crate::launch::handoff::successor_prompt(&brief.path);
        }
        // Launch checks again: the connection may have dropped while
        // the source agent was writing.
        let params = request.successor.params().and_then(|params| {
            anyhow::ensure!(self.view.shell.connected, "the hub disconnected");
            anyhow::ensure!(!self.view.launch.creating, "another launch is in progress");
            Ok(params)
        });
        match params {
            Err(error) => {
                self.finish_handoff(
                    number,
                    (&request.source, &request.successor.provider),
                    None,
                    Some(brief),
                    Some(error.to_string()),
                );
            }
            Ok(params) => {
                if let Some(progress) = &mut self.view.launch.handoff {
                    progress.stage = crate::launch::handoff::Stage::Starting;
                }
                self.view.launch.creating = true;
                let backend = self.backend.clone();
                let spawn = HandoffSpawn {
                    source: request.source.clone(),
                    brief,
                    switch: request.switch,
                };
                self.push_in_flight(Box::pin(async move {
                    let result = backend.spawn(params).await;
                    Completion::Spawn(number, request.successor, Some(spawn), result)
                }));
            }
        }
        true
    }

    pub(crate) async fn spawned(
        &mut self,
        number: u64,
        request: NewSession,
        handoff: Option<HandoffSpawn>,
        result: Result<Value>,
    ) -> bool {
        // One left to the background: another launch may be out now, and
        // nothing of that one is this answer's.
        let background = self.background.remove(&number);
        let detached = background.is_some();
        if let Some(shown) = &background {
            self.view.launch.setting_up.remove(&shown.session);
        } else {
            self.view.launch.creating = false;
            self.view.launch.resuming = None;
        }
        // The window that launched is waiting on this receipt.
        self.urgent = true;
        let resume_shown = self.resume_shown.take_if(|_| !detached);
        let resume_shown = resume_shown.filter(|r| r.number == number);
        // From here the session is the hub's to name: reads and
        // subscriptions for it go ahead.
        let mut launch_shown = background.or_else(|| {
            let shown = self.launch_shown.take();
            shown.filter(|l| l.number == number)
        });
        if let Err(error) = &result
            && !detached
            && let Some(shown) = launch_shown.take()
        {
            match self.repropose(shown, &request, error).await {
                // Sent again: this launch is still out.
                None => {
                    self.dirty = true;
                    return true;
                }
                Some(shown) => launch_shown = Some(shown),
            }
        }
        // What the hub reported at work while the launch was out.
        let seen_at_work = if detached {
            Default::default()
        } else {
            self.view.launch.shown = None;
            std::mem::take(&mut self.seen_at_work)
        };
        let result = result.and_then(|value| {
            let spawned = Spawned::parse(&value);
            let id = spawned.session().cloned().ok_or_else(|| {
                anyhow!(
                    "Spawn returned no session ID; outcome unknown. Refresh sessions before retrying"
                )
            })?;
            Ok((id, spawned))
        });
        match result {
            Ok((id, spawned)) => {
                // A handoff's takeover message is staged for review,
                // never sent on the user's behalf.
                let unsent_message = match &handoff {
                    Some(handoff) if !handoff.switch => Some(
                        crate::launch::handoff::successor_prompt(&handoff.brief.path),
                    ),
                    _ => (!request.message.trim().is_empty() && !spawned.message_queued)
                        .then(|| request.message.clone()),
                };
                // An isolated worktree is where the agent runs, not the
                // project folder the form named.
                let cwd = spawned
                    .worktree
                    .as_ref()
                    .and_then(|w| w.execution_cwd())
                    .unwrap_or(request.cwd.trim())
                    .to_owned();
                let row = SessionPatch {
                    session_id: Some(id.clone()),
                    cwd: Some(cwd.as_str().into()),
                    label: Some(request.label.trim().to_owned()),
                    transport: Some(Transport::Stream),
                    mode: Some(SessionMode::Unknown),
                    provider: Some(request.provider.clone()),
                    model: Some(request.model.clone()),
                    ..Default::default()
                };
                if let Some(shown) = &launch_shown {
                    if shown.session != id {
                        // The hub (or the machine it handed the launch to)
                        // named the session itself: what was shown under the
                        // proposed id is this session's, and moves to it.
                        self.sessions.remove(&shown.session);
                        // Nor is that id kept as a row just made: no read
                        // will ever list it.
                        self.created_rows
                            .retain(|row| row.id() != Some(&shown.session));
                        self.fleet_dirty = true;
                        // A reading of this session at work that came before
                        // the receipt (so named no bubble) was its first turn.
                        let turned = seen_at_work.contains(&id)
                            || self
                                .sessions
                                .get(&id)
                                .is_some_and(crate::sessions::session_controller::at_work);
                        for pending in &mut self.view.sessions.pending_messages {
                            if pending.session == shown.session {
                                pending.session = id.clone();
                                if pending.launch && turned {
                                    self.launch_turned.insert(pending.number);
                                }
                            }
                        }
                    }
                    // What the receipt knows that the row shown did not: the
                    // worktree the agent runs in. Nothing else of the row is
                    // touched: a snapshot may already have moved it on, and
                    // the receipt's own mode is only "not known yet". Nor is
                    // its folder without a worktree: the form's is no news,
                    // and the hub's (from a snapshot) may already be there.
                    let worktree = spawned
                        .worktree
                        .as_ref()
                        .and_then(|w| w.execution_cwd())
                        .is_some();
                    if self
                        .sessions
                        .get(&id)
                        .is_some_and(|row| worktree || row.cwd.is_empty())
                    {
                        self.upsert_patch(&SessionPatch {
                            session_id: Some(id.clone()),
                            cwd: Some(cwd.as_str().into()),
                            ..Default::default()
                        });
                    }
                }
                // Preserve the acknowledged identity across an older fleet read.
                if !self.sessions.contains_key(&id) {
                    self.upsert_patch(&row);
                } else if request.resume_session_id.is_some()
                    && self.sessions.get(&id).is_some_and(Session::stopped)
                {
                    // A resume of the same id: the held row still
                    // says it ended. The hub accepted the restart, so
                    // it reads Starting until the next snapshot.
                    self.upsert_patch(&SessionPatch::resume_taken(id.clone()));
                }
                self.keep_created_row(row);
                // One the hub took without its message has nothing to follow:
                // the words are back already.
                self.resume_answered(
                    number,
                    (unsent_message.is_none()).then(|| (&id, spawned.message_uuid.clone())),
                );
                // The first message of the user's own launch shows as theirs
                // until the transcript echoes it. A handoff's takeover
                // message is the app's, and a resume that was not on screen
                // has older user rows a bubble could be mistaken for.
                let fresh = request.resume_session_id.is_none();
                let message = request.message.trim();
                if handoff.is_none() && !message.is_empty() {
                    self.settle_launch_message(
                        number,
                        (unsent_message.is_none() && (fresh || resume_shown.is_some()))
                            .then_some((&id, message)),
                        !fresh,
                    );
                }
                // One left to the background never takes the user back from
                // where they have gone since.
                let open = launch_shown.as_ref().is_some_and(|shown| {
                    self.view.sessions.selected.as_ref() == Some(&shown.session)
                });
                if !detached || open {
                    self.select(Some(id.clone())).await;
                }
                // What was asked about the session while it was only shown.
                if let Some(shown) = &launch_shown {
                    self.replay_starting_reads(&shown.session, shown.session == id);
                }
                if fresh && (!detached || open) && self.view.conversation.transcript.rows.is_empty()
                {
                    // A session that has only just started has nothing to
                    // load: no loader between the form and its first rows.
                    self.view.conversation.loading = false;
                }
                // A resume created nothing: it shows as the session picking
                // back up, with no toast.
                let created = spawned
                    .worktree
                    .as_ref()
                    .map(|w| w.notice())
                    .unwrap_or_else(|| {
                        if fresh {
                            "Session created".into()
                        } else {
                            "Session resumed".into()
                        }
                    });
                let notice = if unsent_message.is_some() {
                    format!(
                        "{created}. Initial message delivery was not confirmed; check the conversation before sending the retained draft."
                    )
                } else if fresh || spawned.worktree.is_some() {
                    created
                } else {
                    String::new()
                };
                match launch_shown.filter(|_| detached) {
                    Some(mut shown) => {
                        if open || unsent_message.is_some() {
                            self.view.shell.notice = notice;
                        }
                        // The draft goes to the session the hub started.
                        shown.session = id.clone();
                        self.settle_background(number, &shown, &request, None, unsent_message);
                    }
                    None => {
                        self.view.shell.notice = notice;
                        self.view.launch.spawn_receipt = Some(SpawnReceipt {
                            number,
                            session: Some(id.clone()),
                            error: None,
                            unsent_message,
                        });
                    }
                }
                if let Some(handoff) = handoff {
                    // One conversation runs one agent: the source's ends now
                    // that its successor has started (its history stays).
                    if handoff.switch
                        && !handoff.brief.source_ended
                        && self
                            .sessions
                            .get(&handoff.source)
                            .is_some_and(|source| !source.stopped())
                    {
                        self.request(crate::sessions::requests::Request::EndSession {
                            session: handoff.source.to_string(),
                            processes: false,
                        });
                    }
                    let switch = handoff.switch;
                    self.finish_handoff(
                        number,
                        (&handoff.source, &request.provider),
                        Some(id),
                        Some(handoff.brief),
                        None,
                    );
                    if switch {
                        if let Some(receipt) = &mut self.view.launch.handoff_receipt {
                            receipt.switched = true;
                        }
                        let name = request.provider.label();
                        self.view.shell.notice = match &spawned.carry_over_error {
                            None => format!(
                                "Switched to {name}: it picks up from a summary of the conversation"
                            ),
                            Some(why) => format!(
                                "Switched to {name}, but the queue, links and agents stay with \
                                 the earlier session: {why}"
                            ),
                        };
                    }
                }
                self.fetch_fleet_fresh();
            }
            // A failed handoff launch is the handoff's to report; the
            // New Agent form never shows another flow's error.
            Err(error) => {
                // Take back what a launch or a resume showed ahead of this
                // answer.
                if let Some(shown) = &launch_shown {
                    self.unshow_launch(shown).await;
                }
                self.settle_launch_message(number, None, false);
                self.resume_answered(number, None);
                if let Some(resume) = resume_shown {
                    // The row still reads Starting (as shown here, or by a
                    // snapshot the hub sent before it refused): it goes back
                    // to what it was. One a snapshot has since moved on is
                    // left alone. Either way the hub is asked what is true.
                    if self
                        .sessions
                        .get(&resume.session)
                        .is_some_and(Session::starting)
                    {
                        self.sessions.insert(resume.session, resume.before);
                        self.fleet_dirty = true;
                    }
                    // A read asked before the refusal may still say
                    // Starting: it is read again once that one lands.
                    self.fetch_fleet_fresh();
                }
                match launch_shown.filter(|_| detached) {
                    Some(shown) => {
                        let message = request.message.trim();
                        let unsent = (!message.is_empty()).then(|| request.message.clone());
                        let error = Some(error.to_string());
                        self.settle_background(number, &shown, &request, error, unsent);
                    }
                    None => self.launch_failed(number, request, handoff, error),
                }
            }
        }
        true
    }

    fn launch_failed(
        &mut self,
        number: u64,
        request: NewSession,
        handoff: Option<HandoffSpawn>,
        error: anyhow::Error,
    ) {
        match handoff {
            Some(handoff) => self.finish_handoff(
                number,
                (&handoff.source, &request.provider),
                None,
                Some(handoff.brief),
                Some(error.to_string()),
            ),
            None => {
                self.view.launch.spawn_receipt = Some(SpawnReceipt {
                    number,
                    session: None,
                    error: Some(error.to_string()),
                    unsent_message: None,
                });
            }
        }
    }

    pub(crate) fn installed_read(&mut self, result: Result<Value>) -> bool {
        self.installed_pending = false;
        // A failed check keeps the last answer; unknown never nags.
        if let Some((installed, agents, codex_access)) = result.ok().and_then(|rows| {
            Some((
                crate::wire::dto::launch::installed(&rows)?,
                crate::wire::dto::launch::acp_agents(&rows)?,
                crate::wire::dto::launch::codex_access(&rows),
            ))
        }) {
            self.view.launch.installed = installed;
            self.view.launch.acp_agents = agents;
            self.view.launch.codex_access = codex_access;
            self.dirty = true;
        }
        true
    }
}
