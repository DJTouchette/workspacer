use super::{
    Assistant, Capabilities, Journal, Kind, OriginRecord, PROTOCOL, Update, dispatch_id, now,
    sanitize_entry, valid_id,
};
use crate::{
    Caller, Handle,
    protocol::Event,
    services::{
        fleet::child_finishes::STOPPED_BY_USER,
        launch::{agent_lifecycle::Operation, receipt::SpawnReceipt},
        sessions::{
            chat_items::{self, ChatItems},
            linked_key,
            row::SessionRow,
        },
    },
};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use workspacer_kernel::methods;
pub trait Link: Send + Sync + 'static {
    fn dispatch_enabled(&self, peer: &str) -> bool;
    fn call<'a>(&'a self, peer: &'a str, method: &'a str, params: Value) -> Operation<'a, Value>;
}
impl Link for crate::federation::Routes {
    fn dispatch_enabled(&self, peer: &str) -> bool {
        self.dispatch_enabled(peer)
    }
    fn call<'a>(&'a self, peer: &'a str, method: &'a str, params: Value) -> Operation<'a, Value> {
        Box::pin(self.forward(peer, method, params))
    }
}
/// The owner of what the user's assistant dispatches: the role, not one of its
/// conversations. Never a session's id.
pub(crate) use crate::services::fleet::lookout::reports::PARENT as ASSISTANT;
/// How long a peer may not know a dispatch before its owner hears of that.
const UNKNOWN_MS: i64 = 2 * 60_000;
/// How long a stop or a close of the assistant's waits for the agent to end.
const STOP_BUDGET: Duration = Duration::from_secs(10);
pub trait Delivery: Send + Sync + 'static {
    /// The assistant as it is now, when `owner` is one of its conversations or
    /// [`ASSISTANT`].
    fn assistant(&self, _owner: &str) -> Option<Assistant> {
        None
    }
    /// The assistant closed this agent itself: nothing it had to say matters.
    fn forget<'a>(&'a self, _session: &'a str) -> Operation<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// Resolve only a live local parent, including authenticated succession.
    fn recipient<'a>(&'a self, owner: &'a str) -> Operation<'a, Option<String>>;
    /// Ok means the owner engine acknowledged this exact wake, not merely that
    /// bytes were written to a transport. [`NotDelivered`] means it certainly
    /// did not arrive, and it is tried again; any other error retains uncertain
    /// delivery.
    fn deliver<'a>(
        &'a self,
        recipient: &'a str,
        record: &'a OriginRecord,
        update: &'a Update,
    ) -> Operation<'a, ()>;
    /// Optional local durable receipt lookup. Never accept peer assertions here.
    fn confirmed<'a>(&'a self, _record: &'a OriginRecord, _seq: u64) -> Operation<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}
/// The owner did not take a wake: nothing arrived.
#[derive(Debug)]
pub struct NotDelivered(pub String);
impl std::fmt::Display for NotDelivered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the wake was not taken: {}", self.0)
    }
}
impl std::error::Error for NotDelivered {}
pub(crate) trait Booking: Send + Sync {
    fn local_session_id(&self) -> &str;
    /// Runs after remote cwd preparation, before the one and only engine call.
    /// Returns trusted local receipt fields and the rendered message.
    fn prepare<'a>(&'a self, record: &'a OriginRecord, prepared: &'a Value)
    -> Operation<'a, Value>;
}
/// What an agent of this hub stopped there.
#[derive(Clone, Copy, PartialEq)]
enum Stop {
    /// Only the turn.
    Turn,
    Session,
    /// The assistant closed its own agent: it needs no news of that.
    Closed,
}
pub struct Origin {
    journal: Journal<OriginRecord>,
    link: Arc<dyn Link>,
    delivery: Arc<dyn Delivery>,
    hub: Handle,
    deliveries: tokio::sync::Mutex<()>,
    observing: tokio::sync::watch::Sender<bool>,
    /// The wake of each dispatch that was refused: its seq, how often, and when
    /// to try it again.
    pub(super) refused: Mutex<BTreeMap<String, (u64, u32, i64)>>,
    /// One fetch of a dispatch's reports at a time.
    fetching: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Dispatches their peer does not know, and since when.
    unknown: Mutex<BTreeMap<String, i64>>,
    /// Sessions there that an agent here stopped. The peer says that the user
    /// did.
    stopped: Mutex<BTreeMap<String, Stop>>,
    /// Dispatches whose launch has not answered yet: the peer may not know
    /// them for as long as that takes.
    launching: Mutex<BTreeSet<String>>,
    /// Where the owner's chat says which agents it started.
    chat_items: std::sync::OnceLock<Arc<ChatItems>>,
}
/// A dispatch in [`Origin::launching`].
struct Launching<'a>(&'a Origin, &'a str);
impl<'a> Launching<'a> {
    fn of(origin: &'a Origin, id: &'a str) -> Self {
        origin.launching.lock().unwrap().insert(id.into());
        Self(origin, id)
    }
}
impl Drop for Launching<'_> {
    fn drop(&mut self) {
        self.0.launching.lock().unwrap().remove(self.1);
    }
}
/// How long a worker may say nothing before its sessions here may expire (ms).
const WAITS: i64 = 14 * 24 * 60 * 60 * 1000;
/// Its outcome is known here, whether or not its owner took it yet.
fn resolved(row: &OriginRecord) -> bool {
    row.state == "done"
        || row.state == "failed"
        || row.unclaimed
        || row.last_update.as_ref().is_some_and(|update| {
            // One that was told already has gone on since.
            update.terminal && !(row.follows && update.seq <= row.acked_seq)
        })
}
impl Origin {
    pub fn open(
        root: PathBuf,
        hub: Handle,
        link: Arc<dyn Link>,
        delivery: Arc<dyn Delivery>,
    ) -> Result<Arc<Self>> {
        let journal = Journal::open_legacy(
            root.join("remote-dispatch-origin.json"),
            root.join("remote-dispatches.json"),
            "dispatchId",
            "id",
            |record: &OriginRecord| {
                if !valid_id(&record.dispatch_id)
                    || record.peer.is_empty()
                    || record.owner_session_id.is_empty()
                    || record.acked_seq > super::MAX_SEQ
                    || !matches!(record.state.as_str(), "open" | "done" | "failed" | "lost")
                {
                    bail!("invalid origin dispatch journal")
                }
                if record.local_session_id.as_ref().is_some_and(|id| {
                    id.strip_prefix("paired:")
                        .is_none_or(|uuid| uuid::Uuid::parse_str(uuid).is_err())
                }) {
                    bail!("invalid paired proxy identity")
                }
                if let Some(update) = &record.last_update {
                    update.validate()?;
                    // Work that is followed can go on as another session.
                    if update.dispatch_id != record.dispatch_id
                        || !record.follows
                            && record
                                .session_id
                                .as_ref()
                                .is_some_and(|session| session != &update.session_id)
                    {
                        bail!("invalid retained remote evidence")
                    }
                }
                if record
                    .delivering_seq
                    .is_some_and(|seq| seq == 0 || seq > super::MAX_SEQ)
                {
                    bail!("invalid delivery receipt")
                }
                Ok(record.dispatch_id.clone())
            },
        )?;
        // Old 'lost' meant missing remote knowledge, never proof of no effect.
        if journal.list().iter().any(|row| row.state == "lost") {
            journal.change(|rows| {
                for row in rows.values_mut() {
                    if row.state == "lost" {
                        row.state = "open".into();
                        row.note =
                            Some("Remote outcome unknown; do not repeat spawn or wake".into());
                    }
                }
                Ok(())
            })?;
        }
        Ok(Arc::new(Self {
            journal,
            link,
            delivery,
            hub,
            deliveries: tokio::sync::Mutex::new(()),
            observing: tokio::sync::watch::channel(true).0,
            refused: Default::default(),
            fetching: Default::default(),
            unknown: Default::default(),
            stopped: Default::default(),
            launching: Default::default(),
            chat_items: Default::default(),
        }))
    }
    pub(crate) fn set_chat_items(&self, chat_items: Arc<ChatItems>) {
        let _ = self.chat_items.set(chat_items);
    }
    pub(crate) fn migrate_paired_peer(&self, peer: &str) -> Result<()> {
        let hash = peer
            .strip_prefix("paired-")
            .filter(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| anyhow!("invalid paired connection identity"))?;
        let legacy = format!("@paired:{hash}");
        if self
            .journal
            .list()
            .iter()
            .any(|record| record.peer == legacy && record.local_session_id.is_some())
        {
            self.journal.change(|rows| {
                for record in rows.values_mut() {
                    if record.peer == legacy && record.local_session_id.is_some() {
                        record.peer = peer.into();
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }
    pub(crate) fn observer_ready(&self, ready: bool) {
        self.observing.send_replace(ready);
    }
    pub fn records(&self) -> Vec<OriginRecord> {
        let mut rows = self.journal.list();
        rows.sort_by_key(|row| std::cmp::Reverse(row.opened_at));
        rows
    }
    /// The sessions here that wait for a worker on a linked machine, and heard
    /// of it in the last [`WAITS`]: a machine that is gone never answers.
    pub(crate) fn waiting(&self) -> std::collections::BTreeSet<String> {
        let rows = self.journal.list().into_iter();
        let open = rows.filter(|row| {
            let last = row.last_update.as_ref();
            let changed = last.map_or(row.opened_at, |last| last.ts.max(row.opened_at));
            now().saturating_sub(changed) < WAITS
                && (!resolved(row) || last.is_some_and(|last| last.seq > row.acked_seq))
        });
        let mut ids: std::collections::BTreeSet<String> = open
            .flat_map(|row| [Some(row.owner_session_id), row.local_session_id])
            .flatten()
            .collect();
        ids.remove("");
        ids
    }
    /// Called only at the broker's qualified-call boundary AFTER provenance
    /// sanitization; the peer applies its own execution policy.
    pub(crate) async fn forward_sanitized(
        &self,
        caller: &Caller,
        peer: &str,
        params: Value,
    ) -> Result<Value> {
        self.forward_booked(caller, peer, params, None).await
    }
    /// An agent here starts one on `peer`, and its chat says so. Only an agent
    /// has an owner named for it (`admission::sanitize`).
    pub(crate) async fn forward_booked(
        &self,
        caller: &Caller,
        peer: &str,
        params: Value,
        booking: Option<Arc<dyn Booking>>,
    ) -> Result<Value> {
        let said = |key: &str| params[key].as_str().unwrap_or_default().to_owned();
        let [owner, label, task, provider, resumed] = [
            "dispatchOwnerSessionId",
            "label",
            "message",
            "provider",
            "resumeSessionId",
        ]
        .map(said);
        let paired = booking.is_some();
        let receipt = self.forward_owned(caller, peer, params, booking).await?;
        // As this hub's clients list it. A paired worker has an id of its own here.
        let read = SpawnReceipt::read(&receipt);
        let there = read.session().or(receipt.as_str());
        if let (Some(there), Some(chat)) = (there, self.chat_items.get())
            && resumed.is_empty()
        {
            let id = match paired {
                true => there.to_owned(),
                false => linked_key(peer, there),
            };
            let provider = match provider.trim() {
                "" => "claude",
                named => named,
            };
            let item = chat_items::agent(&id, &label, &task, provider, chat_items::by(true));
            chat.put(&owner, item);
        }
        Ok(receipt)
    }
    async fn forward_owned(
        &self,
        caller: &Caller,
        peer: &str,
        mut params: Value,
        booking: Option<Arc<dyn Booking>>,
    ) -> Result<Value> {
        let mut observing = self.observing.subscribe();
        while !*observing.borrow() {
            observing.changed().await?;
        }
        if caller.federated || !caller.plugin_id.is_empty() {
            bail!("remote worker dispatch is one hop and unavailable to plugins")
        }
        if !self.link.dispatch_enabled(peer) {
            bail!(
                "peer is not enabled for worker dispatch: allow {peer} to run work this hub sends it (Settings › Remote › Linked machines)"
            )
        }
        anyhow::ensure!(params.is_object(), "spawn parameters must be an object");
        let map = params
            .as_object_mut()
            .ok_or_else(|| anyhow!("spawn parameters must be an object"))?;
        map.remove("remoteOrigin");
        // The peer names the session it starts; an id proposed here would be
        // dropped on the way, leaving the client showing a thread nobody has.
        if map.get("sessionId").is_some_and(|id| !id.is_null()) {
            bail!(
                "sessionId cannot be proposed for a launch on another hub; its reply names the session"
            )
        }
        let cwd = map
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|cwd| !cwd.trim().is_empty())
            .ok_or_else(|| anyhow!("remote spawn requires an explicit remote cwd"))?
            .to_owned();
        let owner = map
            .get("dispatchOwnerSessionId")
            .and_then(Value::as_str)
            .filter(|owner| !owner.is_empty())
            .map(str::to_owned);
        let Some(owner) = owner else {
            return self.link.call(peer, methods::LAUNCH_SPAWN, params).await;
        };
        anyhow::ensure!(
            owner != ASSISTANT,
            "remote dispatch requires a live local owner"
        );
        // What the assistant starts belongs to the user: it reports to the
        // role, whichever conversation that has by then.
        let assistant = self
            .delivery
            .assistant(&owner)
            .filter(|_| booking.is_none());
        let owner = if assistant.is_some() {
            ASSISTANT.to_owned()
        } else {
            owner
        };
        let acp = params["provider"] == "acp";
        if assistant.is_some() && (acp || !self.reports_back(peer).await?) {
            let map = params.as_object_mut().unwrap();
            map.remove("dispatchOwnerSessionId");
            map.remove("parentSessionId");
            let mut receipt = self.link.call(peer, methods::LAUNCH_SPAWN, params).await?;
            if let Some(receipt) = receipt.as_object_mut() {
                receipt.insert("reportsToYou".into(), false.into());
                let why = if acp {
                    "a custom (ACP) agent on a linked machine has no way to.".to_owned()
                } else {
                    format!(
                        "{peer} runs an older Workspacer, which cannot send its reports. Tell the user that updating {peer} fixes it."
                    )
                };
                receipt.insert(
                    "note".into(),
                    format!("This agent does NOT report to you: {why} Look yourself (get_conversation with hub {peer} and lastMessage:true) when the user asks.").into(),
                );
            }
            return Ok(receipt);
        }
        if self.delivery.recipient(&owner).await?.is_none() {
            bail!("remote dispatch requires a live local owner")
        }
        for key in [
            "manager",
            "resumeSessionId",
            "retrySourceSessionId",
            "profileId",
            "mcpItemIds",
            "launchIntegrationId",
            "template",
            "workflowStepId",
        ] {
            if params
                .get(key)
                .is_some_and(|value| !value.is_null() && value != false && value != "")
            {
                bail!("remote dispatch cannot forward local workflow or process configuration")
            }
        }
        let provider = params["provider"]
            .as_str()
            .filter(|p| !p.is_empty())
            .unwrap_or("claude")
            .to_owned();
        if let Some(why) = crate::services::launch::spawn_plan::unsupported(&provider) {
            bail!(why)
        }
        if provider == "acp" {
            bail!(
                "a custom (ACP) agent starts only on the hub whose config lists it, not on a linked machine"
            )
        }
        let caps: Capabilities = serde_json::from_value(
            self.link
                .call(peer, methods::FLEET_DISPATCH_CAPABILITIES, Value::Null)
                .await?,
        )?;
        if caps.protocol != PROTOCOL || !caps.executes {
            bail!("remote worker dispatch unsupported; upgrade the older endpoint")
        }
        if params["exactModel"] == true && !caps.exact_model {
            bail!("remote endpoint cannot honor exact model selection")
        }
        if assistant.is_none() && !caps.cwds.iter().any(|directory| directory.path == cwd) {
            bail!("choose an actual remote cwd advertised by the peer")
        }
        match caps.providers.iter().find(|p| p.provider == provider) {
            Some(there) if there.takes_work() => {}
            Some(there) if there.found => {
                bail!("{provider} is not signed in on {peer}. Sign in there first.")
            }
            _ => bail!("{provider} is not installed on {peer}. Install it there first."),
        }
        if let Some(schema) = params
            .get("resultSchema")
            .filter(|schema| !schema.is_null())
        {
            crate::services::fleet::worker_results::check_schema(schema)
                .map_err(|error| anyhow!(error))?;
        }
        let follows = caps.follow_ups && booking.is_none();
        let id = dispatch_id()?;
        let record = OriginRecord {
            follows,
            unclaimed: false,
            unreachable: false,
            dispatch_id: id.clone(),
            peer: peer.into(),
            owner_session_id: owner,
            session_id: None,
            cwd: cwd.as_str().into(),
            provider: provider.clone(),
            model: params["model"].as_str().unwrap_or("").into(),
            label: params["label"].as_str().unwrap_or("").into(),
            local_session_id: booking
                .as_ref()
                .map(|booking| booking.local_session_id().into()),
            opened_at: now(),
            acked_seq: 0,
            delivering_seq: None,
            last_update: None,
            state: "open".into(),
            note: None,
            result_schema: params
                .get("resultSchema")
                .filter(|schema| !schema.is_null())
                .cloned(),
            settled: false,
        };
        self.journal.change(|rows| {
            if rows.values().filter(|row| !resolved(row)).count() >= 256 {
                bail!("unresolved remote dispatch limit reached; no worker started")
            };
            while rows.len() >= 256 {
                let Some(oldest) = rows
                    .values()
                    .filter(|row| resolved(row))
                    // One its owner has yet to take goes last.
                    .min_by_key(|row| (row.state == "open", row.opened_at))
                    .map(|row| row.dispatch_id.clone())
                else {
                    break;
                };
                rows.remove(&oldest);
            }
            rows.insert(id.clone(), record.clone());
            Ok(())
        })?;
        self.hub
            .publish_wait(Event::new(
                "agent.dispatch.opened",
                "federation",
                serde_json::to_value(&record)?,
            ))
            .await?;
        let _launching = Launching::of(self, &id);
        // Until the peer is asked to spawn, no worker can have started.
        let mut asked = false;
        let result=async{
            let stamp=json!({"protocol":PROTOCOL,"dispatchId":id});
            let requested_worktree=params["worktree"]==true;
            let mut prepare=json!({"remoteOrigin":stamp,"cwd":cwd,"provider":provider,"worktree":requested_worktree});
            if follows {prepare["followUps"]=true.into();}
            if let Some(assistant)=&assistant {prepare["assistant"]=serde_json::to_value(assistant)?;}
            let prepared=self.link.call(peer,methods::AGENTS_DISPATCH_PREPARE,prepare).await?;
            let actual=prepared["cwd"].as_str().filter(|cwd|!cwd.is_empty()).ok_or_else(||anyhow!("remote preparation returned no cwd"))?;
            // The peer resolves a folder the assistant names, as in a launch of its own.
            let chosen=if assistant.is_some(){prepared["repo"].as_str().unwrap_or("")}else{cwd.as_str()};
            if prepared["repo"]!=chosen||prepared["worktree"]!=requested_worktree||(!requested_worktree&&actual!=chosen){bail!("remote preparation changed the selected repository or isolation request")}
            let mut wire=json!({"remoteOrigin":stamp,"cwd":actual,"provider":provider,"transport":"stream","skipPermissions":false});
            // Checked against what the peer lists as the call goes out.
            if let Some(level)=crate::services::launch::codex_access::named_in(&params){wire["permissionMode"]=level.as_str().into();}
            for key in ["message","label","model","modelIdentity","contextWindow","effort","role","exactModel","toolScope"]{if let Some(value)=params.get(key){wire[key]=value.clone();}}
            // Its agents are the user's, with the access it was told to give them.
            if assistant.is_some(){for key in ["skipPermissions","permissionMode","fullAccess"]{if let Some(value)=params.get(key).filter(|value|!value.is_null()){wire[key]=value.clone();}}}
            let booked=if let Some(booking)=&booking { let booked=booking.prepare(&record,&prepared).await?;wire["message"]=booked["renderedMessage"].clone();Some(booked) }else{None};
            if let Some(schema)=&record.result_schema {let contract=crate::services::fleet::worker_results::result_contract(schema).map_err(|error|anyhow!(error))?;wire["message"]=format!("{}\n\n{contract}",wire["message"].as_str().unwrap_or("")).into();}
            asked=true;
            let response=self.link.call(peer,methods::LAUNCH_SPAWN,wire.clone()).await?;
            let receipt=crate::services::launch::receipt::SpawnReceipt::read(&response);
            let session=receipt.session().ok_or_else(||anyhow!("remote admission uncertain; do not repeat spawn"))?;
            if (booking.is_some()||wire["message"].as_str().is_some_and(|message|!message.trim().is_empty()))&&!receipt.message_queued(){bail!("remote first-message delivery uncertain; do not repeat spawn or initial message")}
            self.attach(&id,session)?;
            self.hub.publish_wait(Event::new("agent.dispatch.registered","federation",json!({"dispatchId":id,"peer":peer,"sessionId":session}))).await?;
            let mut response=response;response["remoteDispatchId"]=id.clone().into();response["dispatchId"]=id.clone().into();response["hub"]=peer.into();response["executionCwd"]=actual.into();
            if follows {response["reportsToYou"]=true.into();}
            if booking.is_none()&&!follows {response["note"]=format!("{peer} runs an older Workspacer: this agent reports to you the first time it finishes, and not when it answers a later message. Look with get_conversation after one.").into();}
            if let Some(booked)=booked {let remote_session=serde_json::Value::from(session);response.as_object_mut().unwrap().extend(booked.as_object().unwrap().clone());response["sessionId"]=record.local_session_id.clone().unwrap().into();response["remoteSessionId"]=remote_session;response["executionTarget"]="paired".into();response.as_object_mut().unwrap().remove("hub");}
            Ok(response)
        }.await;
        if let Err(error) = &result {
            if asked {
                self.uncertain(&id, &error.to_string())?;
            } else {
                self.not_started(&id, &error.to_string())?;
            }
            let _=self.hub.publish_wait(Event::new("agent.dispatch.failed","federation",json!({"dispatchId":id,"peer":peer,"error":error.to_string(),"outcomeUnknown":asked}))).await;
        }
        result
    }
    fn attach(&self, id: &str, session: &str) -> Result<()> {
        self.journal.change(|rows| {
            let record = rows
                .get_mut(id)
                .ok_or_else(|| anyhow!("unknown dispatch"))?;
            if record
                .session_id
                .as_ref()
                .is_some_and(|prior| prior != session)
                || record
                    .last_update
                    .as_ref()
                    .is_some_and(|update| update.session_id != session)
            {
                bail!("remote spawn receipt differs from authenticated callback session")
            };
            record.session_id = Some(session.into());
            Ok(())
        })
    }
    fn uncertain(&self, id: &str, note: &str) -> Result<()> {
        self.journal.change(|rows| {
            if let Some(record) = rows.get_mut(id)
                && record.state == "open"
            {
                record.note = Some(format!(
                    "Admission unknown; do not repeat spawn. {}",
                    note.chars().take(500).collect::<String>()
                ));
            }
            Ok(())
        })
    }
    fn not_started(&self, id: &str, note: &str) -> Result<()> {
        self.journal.change(|rows| {
            if let Some(record) = rows.get_mut(id) {
                record.state = "failed".into();
                record.note = Some(format!(
                    "No worker was started. {}",
                    note.chars().take(500).collect::<String>()
                ));
            }
            Ok(())
        })
    }
    pub fn reparent(&self, old: &str, new: &str) -> Result<Vec<String>> {
        if old.is_empty() || new.is_empty() || old == new {
            return Ok(vec![]);
        }
        self.journal.change(|rows| {
            let mut changed = vec![];
            for row in rows.values_mut() {
                if (row.state == "open" || row.follows) && row.owner_session_id == old {
                    row.owner_session_id = new.into();
                    changed.push(row.dispatch_id.clone());
                }
            }
            Ok(changed)
        })
    }
    /// Only an envelope stamped by the trusted federation controller can reach
    /// delivery. A peer payload never names its local recipient or filesystem.
    pub async fn update(&self, event: &Event) -> Result<bool> {
        if event.topic != "agent.dispatch.update" || event.hub.is_empty() {
            return Ok(false);
        }
        let update: Update = match event.data.clone().map(serde_json::from_value).transpose() {
            Ok(Some(update)) => update,
            _ => return Ok(false),
        };
        if update.validate().is_err() {
            return Ok(false);
        }
        if let Some(record) = self.followed(&event.hub, &update.dispatch_id) {
            // It says only that there is something to fetch, in order.
            self.fetch(&record.dispatch_id).await?;
            let told = self.journal.get(&record.dispatch_id);
            return Ok(told.is_some_and(|row| row.acked_seq > record.acked_seq));
        }
        let _serial = self.deliveries.lock().await;
        self.accept_and_deliver(&event.hub, update).await
    }
    /// The dispatch `id` to `peer`, when that reports each of its turns.
    fn followed(&self, peer: &str, id: &str) -> Option<OriginRecord> {
        let record = self.journal.get(id)?;
        (record.peer == peer && record.follows).then_some(record)
    }
    /// What `event` is about, when [`Self::fetch`] gets it.
    pub(crate) fn nudged(&self, event: &Event) -> Option<String> {
        let id = event.data.as_ref()?["dispatchId"].as_str()?;
        (event.topic == "agent.dispatch.update").then(|| self.followed(&event.hub, id))??;
        Some(id.to_owned())
    }
    /// Whether an agent started on `peer` with `params` can report each of its
    /// turns to this hub.
    async fn reports_back(&self, peer: &str) -> Result<bool> {
        let asked = self
            .link
            .call(peer, methods::FLEET_DISPATCH_CAPABILITIES, Value::Null)
            .await;
        match asked {
            Ok(caps) => Ok(serde_json::from_value::<Capabilities>(caps)
                .is_ok_and(|caps| caps.follow_ups && caps.protocol == PROTOCOL)),
            // So old that it cannot be asked. Any other failure says nothing of
            // its version, and nothing has been started.
            Err(error) if format!("{error:#}").contains("no provider for") => Ok(false),
            Err(error) => Err(error),
        }
    }
    /// Get what the peer has to report of dispatch `id`, and tell its owner,
    /// one report after the other. Each fetch acknowledges the ones before, and
    /// the peer keeps what it has no acknowledgement for.
    pub(crate) async fn fetch(&self, id: &str) -> Result<()> {
        let one = {
            let mut fetching = self.fetching.lock().unwrap();
            fetching.retain(|_, one| Arc::strong_count(one) > 1);
            fetching.entry(id.to_owned()).or_default().clone()
        };
        let _one = one.lock().await;
        loop {
            let Some(record) = self.journal.get(id).filter(|row| row.follows) else {
                return Ok(());
            };
            if record.state == "failed" {
                return Ok(());
            }
            let peer = record.peer.as_str();
            let mut ask = json!({"dispatchId":id,"ackedSeq":record.acked_seq,"follow":true});
            if record.owner_session_id == ASSISTANT {
                // Its conversation may have been reset since.
                ask["assistant"] = serde_json::to_value(self.delivery.assistant(ASSISTANT))?;
            }
            let replay = methods::AGENTS_DISPATCH_REPLAY;
            let reply = match self.link.call(peer, replay, ask).await {
                Ok(reply) => reply,
                Err(error) => {
                    // An older version refuses to have news acknowledged.
                    let ask = json!({"dispatchId":id,"follow":true});
                    match self.link.call(peer, replay, ask).await {
                        Ok(reply) if reply["updates"].is_null() => reply,
                        _ => return Err(error),
                    }
                }
            };
            if reply["state"] == "unknown" {
                return self.unknown(&record).await;
            }
            self.unknown.lock().unwrap().remove(id);
            let Some(updates) = reply["updates"].as_array() else {
                // It went back to an older version, which reports one end.
                return self.journal.change(|rows| {
                    if let Some(row) = rows.get_mut(id) {
                        row.follows = false;
                    }
                    Ok(())
                });
            };
            let mut updates: Vec<Update> = updates
                .iter()
                .filter_map(|update| serde_json::from_value(update.clone()).ok())
                .filter(|update: &Update| {
                    update.validate().is_ok()
                        && update.dispatch_id == id
                        && update.seq > record.acked_seq
                })
                .collect();
            updates.sort_by_key(|update| update.seq);
            if updates.is_empty() {
                let state = if reply["state"] == "running" {
                    "open"
                } else {
                    "done"
                };
                let session = reply["sessionId"].as_str().filter(|id| !id.is_empty());
                let same = |row: &OriginRecord| {
                    row.state == state
                        && row.settled
                        && !row.unreachable
                        && row.note.is_none()
                        && session.is_none_or(|id| row.session_id.as_deref() == Some(id))
                };
                if !same(&record) {
                    self.journal.change(|rows| {
                        if let Some(row) = rows.get_mut(id) {
                            row.state = state.into();
                            row.settled = true;
                            row.unreachable = false;
                            row.note = None;
                            if let Some(session) = session
                                && row.session_id.as_deref() != Some(session)
                            {
                                row.session_id = Some(session.into());
                                // It is of the session before.
                                row.last_update = None;
                            }
                        }
                        Ok(())
                    })?;
                }
                return Ok(());
            }
            let ends = updates.iter().any(|update| update.terminal);
            for update in updates {
                let seq = update.seq;
                let _serial = self.deliveries.lock().await;
                self.accept_and_deliver(peer, update).await?;
                if self.journal.get(id).is_none_or(|row| row.acked_seq < seq) {
                    // Nobody takes it now. It is fetched again, but must not
                    // hold up other work for an owner that is gone.
                    let away = ends
                        && !record.unclaimed
                        && self
                            .delivery
                            .recipient(&record.owner_session_id)
                            .await?
                            .is_none();
                    if away {
                        self.journal.change(|rows| {
                            if let Some(row) = rows.get_mut(id) {
                                row.unclaimed = true;
                            }
                            Ok(())
                        })?;
                    }
                    return Ok(());
                }
            }
        }
    }
    /// The peer knows nothing of `record`: it lost its records, or the spawn
    /// never reached it. Its owner hears so once, and nothing waits any more.
    async fn unknown(&self, record: &OriginRecord) -> Result<()> {
        let id = &record.dispatch_id;
        if self.launching.lock().unwrap().contains(id) {
            return Ok(());
        }
        let since = *(self.unknown.lock().unwrap())
            .entry(id.clone())
            .or_insert_with(now);
        // It may still be starting, or the dispatch on its way.
        if now() - since < UNKNOWN_MS {
            return Ok(());
        }
        if record.state != "done" {
            let what = match &record.session_id {
                Some(_) => {
                    "no longer knows that it reports to you, so you will not hear from it again. Look at it yourself with get_conversation."
                }
                None => "never started it. Start it again if it is still needed.",
            };
            let text = format!("{} {what}", record.peer);
            if !self.tell_last(record, &text).await? {
                return Ok(());
            }
        }
        self.unknown.lock().unwrap().remove(id);
        self.give_up(record, "Its machine has no record of it")
    }
    /// The last that the owner of `record` hears of it. `false`: nobody takes
    /// it now. It is tried again, and holds up no other work meanwhile.
    async fn tell_last(&self, record: &OriginRecord, text: &str) -> Result<bool> {
        let Err(error) = self.notice(record, text).await else {
            return Ok(true);
        };
        if error.downcast_ref::<NotDelivered>().is_none() {
            // It may have arrived.
            eprintln!("remote dispatch notice uncertain: {error:#}");
            return Ok(true);
        }
        if !record.unclaimed {
            self.journal.change(|rows| {
                if let Some(row) = rows.get_mut(&record.dispatch_id) {
                    row.unclaimed = true;
                }
                Ok(())
            })?;
        }
        Ok(false)
    }
    /// Nothing more comes of `record`, for the reason in `note`.
    fn give_up(&self, record: &OriginRecord, note: &str) -> Result<()> {
        self.journal.change(|rows| {
            if let Some(row) = rows.get_mut(&record.dispatch_id) {
                if row.state != "done" {
                    row.state = "failed".into();
                }
                row.follows = false;
                row.settled = true;
                row.note = Some(note.into());
            }
            Ok(())
        })
    }
    /// As if the peer had not known dispatch `id` for `ms`.
    #[cfg(test)]
    pub(super) fn doubt(&self, id: &str, ms: i64) {
        self.unknown.lock().unwrap().insert(id.into(), now() - ms);
    }
    /// Tell the owner of `record` something this hub found out itself.
    async fn notice(&self, record: &OriginRecord, text: &str) -> Result<()> {
        let Some(recipient) = self.delivery.recipient(&record.owner_session_id).await? else {
            return Err(NotDelivered("the owner of a remote dispatch is away".into()).into());
        };
        let session = record.session_id.clone().unwrap_or_default();
        let label = Some(record.label.as_str()).filter(|label| !label.is_empty());
        let update = Update {
            protocol: PROTOCOL,
            dispatch_id: record.dispatch_id.clone(),
            kind: Kind::Progress,
            entry: sanitize_entry(
                &json!({"label":label.unwrap_or("Agent"),"cwd":record.cwd,"note":format!("[workspacer] {text}")}),
                &session,
            ),
            session_id: session,
            // Not one of the peer's.
            seq: 0,
            ts: now(),
            terminal: false,
        };
        self.delivery.deliver(&recipient, record, &update).await
    }
    /// `peer` has been out of reach for long: whoever waits for an agent there
    /// hears that it may be a while, once until it is back. One that is not
    /// `linked` any more does not come back.
    pub(crate) async fn out_of_reach(&self, peer: &str, linked: bool) -> Result<()> {
        for record in self.journal.list() {
            if record.peer != peer
                || !record.follows
                || record.state != "open"
                || record.unreachable && linked
            {
                continue;
            }
            let _serial = self.deliveries.lock().await;
            if !linked {
                let text = format!(
                    "{peer}, the machine it runs on, is no longer linked under that name, so you will not hear from it again."
                );
                if self.tell_last(&record, &text).await? {
                    self.give_up(&record, "Its machine is no longer linked")?;
                }
                continue;
            }
            // First, so that it is never said twice.
            self.journal.change(|rows| {
                if let Some(row) = rows.get_mut(&record.dispatch_id) {
                    row.unreachable = true;
                }
                Ok(())
            })?;
            let text = format!(
                "{peer}, the machine it runs on, has been out of reach for a while. Nothing is lost: what it has to report comes when {peer} is back. There is nothing to do but tell the user, if they wait for it."
            );
            if let Err(error) = self.notice(&record, &text).await {
                eprintln!("remote dispatch owner not told of the link: {error:#}");
            }
        }
        Ok(())
    }
    /// Get everything `peer` has to report, also of agents that had finished:
    /// after the link was down, and now and then, as an event can get lost.
    pub(crate) async fn sweep(&self, peer: &str) -> Result<()> {
        let rows = self.journal.list().into_iter();
        let followed: BTreeSet<_> = rows
            .filter(|row| row.peer == peer && row.follows && row.state != "failed")
            .map(|row| row.dispatch_id)
            .collect();
        if followed.is_empty() {
            return Ok(());
        }
        let ask = json!({"follow":true});
        let reply = self
            .link
            .call(peer, methods::AGENTS_DISPATCH_REPLAY, ask)
            .await;
        let waiting: Vec<String> = match reply {
            Ok(reply) => serde_json::from_value(reply["waiting"].clone()).unwrap_or_default(),
            // An older version by now: each one finds that out.
            Err(_) => followed.iter().cloned().collect(),
        };
        for id in waiting.iter().filter(|id| followed.contains(*id)) {
            if let Err(error) = self.fetch(id).await {
                eprintln!("remote dispatch receipt retained: {error:#}");
            }
        }
        Ok(())
    }
    /// The dispatch whose worker runs as `session` on `peer`.
    fn dispatched(&self, peer: &str, session: &str) -> Option<OriginRecord> {
        let mut rows = self.journal.list().into_iter();
        rows.find(|row| {
            row.peer == peer && row.follows && row.session_id.as_deref() == Some(session)
        })
    }
    /// An agent here, in the session `caller`, is about to call `method` of
    /// `peer`. One the assistant started is stopped before the assistant
    /// closes it, as on this machine: it has no other parent to do it.
    pub(crate) async fn controls(
        &self,
        caller: &str,
        peer: &str,
        method: &str,
        params: &Value,
    ) -> Result<bool> {
        let session = params["sessionId"].as_str().unwrap_or("");
        let signal = params["signal"].as_str().unwrap_or("");
        let closes = method == methods::SESSIONS_CLOSE;
        let stops = closes
            || method == methods::SESSIONS_SIGNAL
                && matches!(signal, "SIGTERM" | "SIGKILL" | "SIGHUP" | "SIGINT");
        let Some(record) = self.dispatched(peer, session).filter(|_| stops) else {
            return Ok(false);
        };
        let its_own =
            record.owner_session_id == ASSISTANT && self.delivery.assistant(caller).is_some();
        {
            let mut stopped = self.stopped.lock().unwrap();
            if stopped.len() >= 1024 {
                stopped.clear();
            }
            let stop = match signal {
                _ if closes && its_own => Stop::Closed,
                "SIGINT" => Stop::Turn,
                _ => Stop::Session,
            };
            stopped.insert(session.into(), stop);
        }
        if !(closes && its_own) {
            return Ok(false);
        }
        let row = async || {
            let ask = json!({"sessionId":session});
            self.link.call(peer, methods::SESSIONS_SNAPSHOT, ask).await
        };
        let runs = |row: &Value| crate::services::sessions::agent_ops::validate_close(row).is_err();
        if !row().await.is_ok_and(|row| runs(&row)) {
            return Ok(false);
        }
        let stop = json!({"sessionId":session,"signal":"SIGTERM"});
        self.link.call(peer, methods::SESSIONS_SIGNAL, stop).await?;
        let deadline = tokio::time::Instant::now() + STOP_BUDGET;
        while row().await.is_ok_and(|row| !SessionRow::new(&row).ended()) {
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "close_session: it was told to stop but is still running; try again shortly"
            );
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Ok(true)
    }
    /// `call` a method of `peer` that stops a session there or sends it a
    /// message, for the agent in session `agent` (`None`: the user).
    pub(crate) async fn controlling<F: Future<Output = Result<Value>>>(
        self: &Arc<Self>,
        agent: Option<&str>,
        peer: &str,
        method: &str,
        params: Value,
        call: impl FnOnce(Value) -> F,
    ) -> Result<Value> {
        let named = json!({"sessionId":params["sessionId"],"signal":params["signal"]});
        if method == methods::SESSIONS_SEND_MESSAGE {
            let answer = call(params).await?;
            let session = named["sessionId"].as_str().unwrap_or("");
            if let Some(id) = self.messaged(peer, session) {
                // The agent learns at once whom to answer, if that changed.
                let origin = self.clone();
                tokio::spawn(async move {
                    if let Err(error) = origin.fetch(&id).await {
                        eprintln!("remote dispatch receipt retained: {error:#}");
                    }
                });
            }
            return Ok(answer);
        }
        let Some(agent) = agent else {
            return call(params).await;
        };
        let answer = match self.controls(agent, peer, method, &named).await {
            Ok(stopped) => call(params).await.map(|mut answer| {
                if stopped {
                    crate::services::sessions::agent_ops::stopped_first(&mut answer);
                }
                answer
            }),
            Err(error) => Err(error),
        };
        self.controlled(method, &named, answer.is_ok()).await;
        answer
    }
    /// How the call that [`Self::controls`] came before went.
    pub(crate) async fn controlled(&self, method: &str, params: &Value, worked: bool) {
        let session = params["sessionId"].as_str().unwrap_or("");
        let known = self.stopped.lock().unwrap().get(session).copied();
        if !worked {
            self.stopped.lock().unwrap().remove(session);
        } else if known == Some(Stop::Closed)
            && method == methods::SESSIONS_CLOSE
            && let Err(error) = self.delivery.forget(session).await
        {
            eprintln!("reports of a closed remote agent remain: {error:#}");
        }
    }
    /// A message of this hub reached `session` on `peer`: it works again. What
    /// to fetch from now on.
    pub(crate) fn messaged(&self, peer: &str, session: &str) -> Option<String> {
        let record = self.dispatched(peer, session)?;
        self.stopped.lock().unwrap().remove(session);
        if record.state == "done" {
            let reopened = self.journal.change(|rows| {
                if let Some(row) = rows.get_mut(&record.dispatch_id) {
                    row.state = "open".into();
                }
                Ok(())
            });
            if let Err(error) = reopened {
                eprintln!("remote dispatch not reopened: {error:#}");
            }
        }
        Some(record.dispatch_id)
    }
    async fn accept_and_deliver(&self, peer: &str, mut update: Update) -> Result<bool> {
        let Some(record) = self.journal.get(&update.dispatch_id) else {
            return Ok(false);
        };
        // One that reports each turn goes on after an end, and may go on as
        // another session.
        let follows = record.follows;
        if record.peer != peer
            || !follows && record.state != "open"
            || update.seq <= record.acked_seq
            || !follows
                && record
                    .session_id
                    .as_ref()
                    .is_some_and(|session| session != &update.session_id)
        {
            return Ok(false);
        }
        if let Some(prior) = &record.last_update {
            if !follows
                && (prior.session_id != update.session_id
                    || prior.terminal && update.seq != prior.seq)
                || update.seq < prior.seq
            {
                return Ok(false);
            }
            if update.seq == prior.seq {
                update = prior.clone();
            }
        }
        update.entry = sanitize_entry(&update.entry, &update.session_id);
        let known = record
            .last_update
            .as_ref()
            .is_some_and(|prior| prior.seq >= update.seq);
        // The peer repeats it every few seconds while nobody takes it.
        if !known || record.session_id.is_none() {
            self.journal.change(|rows| {
                let record = rows
                    .get_mut(&update.dispatch_id)
                    .ok_or_else(|| anyhow!("unknown dispatch"))?;
                if record.session_id.is_none() || follows {
                    record.session_id = Some(update.session_id.clone());
                }
                if !known {
                    record.last_update = Some(update.clone());
                }
                Ok(())
            })?;
        }
        // A prior interrupted send remains unknown even if the peer replays it.
        // What the peer said since is a message of its own.
        let interrupted = record.delivering_seq.is_some_and(|seq| update.seq <= seq);
        let assistant = record.owner_session_id == ASSISTANT;
        // The assistant's reports are kept by number: one put there twice is
        // one report. Anyone else may have read it already.
        if interrupted && !assistant {
            if follows {
                self.acknowledge(&update)?;
            }
            return Ok(false);
        }
        let stop = {
            let stopped = self.stopped.lock().unwrap();
            stopped.get(&update.session_id).copied()
        };
        if stop == Some(Stop::Closed) && assistant {
            // However that ended it: it knows.
            self.acknowledge(&update)?;
            return Ok(true);
        }
        if update.entry["ended"] == STOPPED_BY_USER
            && let Some(stop) = stop
        {
            // An agent here did, not the user there.
            let entry = update.entry.as_object_mut().unwrap();
            entry.remove("ended");
            if stop != Stop::Turn {
                entry.insert("stopped".into(), true.into());
            }
        }
        let refusals = {
            let refused = self.refused.lock().unwrap();
            let refused = refused.get(&update.dispatch_id).copied();
            // News does not wait out an earlier wake's refusals.
            refused.filter(|(seq, ..)| *seq == update.seq)
        };
        if refusals.is_some_and(|(.., again)| now() < again) {
            return Ok(false);
        }
        let Some(recipient) = self.delivery.recipient(&record.owner_session_id).await? else {
            return Ok(false);
        };
        self.journal.change(|rows| {
            let record = rows
                .get_mut(&update.dispatch_id)
                .ok_or_else(|| anyhow!("unknown dispatch"))?;
            record.delivering_seq = Some(update.seq);
            record.note = Some(
                "Wake delivery in progress; interruption is unknown, never resend blindly".into(),
            );
            Ok(())
        })?;
        if let Err(error) = self.delivery.deliver(&recipient, &record, &update).await {
            if error.downcast_ref::<NotDelivered>().is_some() {
                let count = refusals.map_or(1, |(_, count, _)| count + 1);
                let wait = crate::services::fleet::delivery::retry_after(count).unwrap_or(300_000);
                self.refused.lock().unwrap().insert(
                    update.dispatch_id.clone(),
                    (update.seq, count, now() + wait),
                );
                self.journal.change(|rows| {
                    let record = rows
                        .get_mut(&update.dispatch_id)
                        .ok_or_else(|| anyhow!("unknown dispatch"))?;
                    record.delivering_seq = None;
                    record.note = Some("Its owner did not take the wake yet".into());
                    Ok(())
                })?;
            }
            return Err(error);
        }
        self.refused.lock().unwrap().remove(&update.dispatch_id);
        self.acknowledge(&update)?;
        // The next fetch says so to a peer that reports each turn.
        if update.terminal && !follows {
            self.settle(peer, &update.dispatch_id, update.seq).await?;
        }
        Ok(true)
    }
    /// Tell the peer that its final report arrived, until it has heard so.
    async fn settle(&self, peer: &str, id: &str, seq: u64) -> Result<()> {
        let acknowledged = self
            .link
            .call(
                peer,
                methods::AGENTS_DISPATCH_REPLAY,
                json!({"dispatchId":id,"ackedSeq":seq}),
            )
            .await;
        if acknowledged.is_ok() {
            self.journal.change(|rows| {
                if let Some(record) = rows.get_mut(id) {
                    record.settled = true;
                }
                Ok(())
            })?;
        }
        Ok(())
    }
    fn acknowledge(&self, update: &Update) -> Result<()> {
        self.journal.change(|rows| {
            let record = rows
                .get_mut(&update.dispatch_id)
                .ok_or_else(|| anyhow!("unknown dispatch"))?;
            record.acked_seq = record.acked_seq.max(update.seq);
            record.unclaimed = false;
            record.delivering_seq = None;
            record.note = None;
            if update.terminal {
                record.state = "done".into();
            }
            if record.follows {
                record.settled = false;
            }
            if record.session_id.is_none() {
                record.session_id = Some(update.session_id.clone());
            }
            Ok(())
        })
    }
    pub async fn reconcile(&self, peer: &str) -> Result<()> {
        for record in self
            .journal
            .list()
            .into_iter()
            .filter(|record| record.peer == peer)
        {
            if record.follows {
                // A wake nobody took yet waits its time.
                let waits = {
                    let refused = self.refused.lock().unwrap();
                    refused
                        .get(&record.dispatch_id)
                        .is_some_and(|(.., again)| now() < *again)
                };
                if !waits
                    && (record.state == "open" || record.state == "done" && !record.settled)
                    && let Err(error) = self.fetch(&record.dispatch_id).await
                {
                    eprintln!("remote dispatch receipt retained: {error:#}");
                }
                continue;
            }
            if record.state == "done" {
                if !record.settled {
                    self.settle(peer, &record.dispatch_id, record.acked_seq)
                        .await?;
                }
                continue;
            }
            if record.state != "open" {
                continue;
            }
            if let (Some(seq), Some(update)) = (record.delivering_seq, record.last_update.as_ref())
                && update.seq == seq
                && self.delivery.confirmed(&record, seq).await?
            {
                self.acknowledge(update)?;
                continue;
            }
            // Whether it still waits is the peer's to say, below.
            let waits = |update: &Update| update.kind == Kind::Blocked;
            if let Some(update) = record.last_update.clone()
                && !waits(&update)
                && record.delivering_seq.is_none_or(|seq| seq < update.seq)
            {
                let _serial = self.deliveries.lock().await;
                if let Err(error) = self.accept_and_deliver(peer, update).await {
                    // The other records are not held up by this one's owner.
                    eprintln!("remote dispatch receipt retained: {error}");
                }
            }
            match self.link.call(peer,methods::AGENTS_DISPATCH_REPLAY,json!({"dispatchId":record.dispatch_id})).await{
                Ok(reply) if reply["state"]=="running"=>if let Some(update)=record.last_update.as_ref().filter(|update|waits(update)&&update.seq>record.acked_seq){
                    // Answered meanwhile: its owner need not hear of it any more.
                    let _serial=self.deliveries.lock().await;
                    if self.journal.get(&record.dispatch_id).is_some_and(|row|row.last_update.as_ref()==Some(update)){self.acknowledge(update)?;}
                },
                Ok(reply) if reply["state"]=="unknown"=>self.journal.change(|rows|{if let Some(current)=rows.get_mut(&record.dispatch_id)&& current.state=="open"{current.note=Some(if current.last_update.as_ref().is_some_and(|update|update.terminal){"Remote journal lost; terminal outcome retained locally, wake delivery unconfirmed. Do not repeat spawn or wake."}else{"Remote journal lost; worker outcome unknown. Do not repeat spawn."}.into());}Ok(())})?,_=>{}
            }
        }
        Ok(())
    }
}
