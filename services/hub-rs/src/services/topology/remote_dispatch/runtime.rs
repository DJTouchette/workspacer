//! Host-side observation and delivery for durable origin receipts.
use super::{Assistant, Delivery, Origin, OriginRecord, Update, origin::ASSISTANT};
use crate::{
    Registrar,
    client::Client,
    federation::Routes,
    services::{
        fleet::lookout::{Lookout, reports::Reports},
        fleet::progress::Deliver,
        fleet::task_store::OwnerLookup,
        launch::agent_lifecycle::Operation,
    },
};
use anyhow::Result;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};
use workspacer_kernel::methods;
struct NativeDelivery {
    lookup: OwnerLookup,
    replacements: Option<Arc<crate::services::fleet::manager_replacements::ReplacementState>>,
    send: Deliver,
    workflow: Option<Arc<crate::services::fleet::workflow_runtime::WorkflowRuntime>>,
    /// The user's assistant, and where what it hears goes.
    lookout: Option<(Arc<Lookout>, Arc<Reports>)>,
}
/// How long a link is down before those who wait for an agent there hear it.
const OUT_OF_REACH: Duration = Duration::from_secs(15 * 60);
/// How many ticks apart a connected peer is asked for what was missed.
const SWEEP_TICKS: u32 = 6;
/// How long a closing hub waits for a delivery under way.
const CLOSING: Duration = Duration::from_secs(3);
impl Delivery for NativeDelivery {
    fn assistant(&self, owner: &str) -> Option<Assistant> {
        let (lookout, _) = self.lookout.as_ref()?;
        if owner != ASSISTANT && !lookout.was_lookout(owner) {
            return None;
        }
        let owner = (owner != ASSISTANT).then(|| owner.to_owned());
        Some(Assistant {
            name: lookout.name(),
            session_id: lookout.session_id().or(owner)?,
            earlier: Vec::new(),
        })
    }
    fn forget<'a>(&'a self, session: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            if let Some((_, reports)) = self.lookout.clone() {
                let session = session.to_owned();
                tokio::task::spawn_blocking(move || reports.forget(&session)).await?;
            }
            Ok(())
        })
    }
    fn recipient<'a>(&'a self, owner: &'a str) -> Operation<'a, Option<String>> {
        Box::pin(async move {
            if owner == ASSISTANT {
                // They are kept for it, also while it does not run.
                return Ok(self.lookout.as_ref().map(|_| owner.into()));
            }
            let target = match &self.replacements {
                Some(state) => {
                    let target = state.automatic_wake_target(owner)?;
                    if state.parked_successor(&target) || state.held(&target).is_some() {
                        return Ok(None);
                    }
                    target
                }
                None => owner.into(),
            };
            Ok((self.lookup)(&target)
                .filter(|row| {
                    !crate::services::sessions::row::SessionRow::new(row).over()
                        && row.get("hub").is_none_or(|hub| hub.is_null() || hub == "")
                })
                .map(|_| target))
        })
    }
    fn confirmed<'a>(&'a self, record: &'a OriginRecord, seq: u64) -> Operation<'a, bool> {
        Box::pin(async move {
            Ok(record.local_session_id.as_ref().is_some_and(|session| {
                self.replacements.as_ref().is_some_and(|state| {
                    state.signature(session).as_deref()
                        == Some(&format!("paired:{}:{seq}", record.dispatch_id))
                })
            }))
        })
    }
    fn deliver<'a>(
        &'a self,
        recipient: &'a str,
        record: &'a OriginRecord,
        update: &'a Update,
    ) -> Operation<'a, ()> {
        Box::pin(async move {
            if recipient == ASSISTANT {
                let Some((_, reports)) = self.lookout.clone() else {
                    return Err(super::NotDelivered("no assistant here".into()).into());
                };
                let (id, peer) = (record.dispatch_id.clone(), record.peer.clone());
                let update = update.clone();
                return tokio::task::spawn_blocking(move || {
                    reports.hear_from_afar(&id, &peer, update.seq, update.kind, &update.entry)
                })
                .await?;
            }
            // Only a send whose answer was lost may have arrived.
            self.tell(recipient, record, update).await.map_err(|error| {
                if crate::services::fleet::delivery::refused(&error) {
                    super::NotDelivered(format!("{error:#}")).into()
                } else {
                    error
                }
            })
        })
    }
}
impl NativeDelivery {
    async fn tell(&self, recipient: &str, record: &OriginRecord, update: &Update) -> Result<()> {
        let _admission = self
            .replacements
            .as_ref()
            .map(|state| state.admit(&[recipient]))
            .transpose()?;
        // Revalidate after journaling the delivery intent and before the engine
        // mutation. A concurrent replacement must not reroute this send.
        anyhow::ensure!(
            self.recipient(recipient).await?.as_deref() == Some(recipient),
            "remote wake owner changed before delivery; outcome retained"
        );
        let mut entry = match &self.workflow {
            Some(workflow) => super::paired::result_entry(record, update, workflow)?,
            None => update.entry.clone(),
        };
        if record.local_session_id.is_none() {
            entry["hub"] = record.peer.as_str().into();
        }
        let signature = record.local_session_id.as_ref().map(|session| {
            (
                session.clone(),
                format!("paired:{}:{}", record.dispatch_id, update.seq),
            )
        });
        if let (Some(state), Some((session, signature))) = (&self.replacements, &signature)
            && state.signature(session).as_deref() == Some(signature)
        {
            return Ok(());
        }
        if let (Some(workflow), Some(session)) = (&self.workflow, &record.local_session_id) {
            let history = workflow.tasks.snapshot()?;
            if let Some(task) = history.tasks.iter().find(|task| {
                task["attempts"].as_array().is_some_and(|attempts| {
                    attempts
                        .iter()
                        .any(|attempt| attempt["sessionId"] == *session)
                })
            }) {
                let next =
                    crate::services::fleet::workflow_runtime::instructions(task, &history.tasks);
                entry["workflowInstructions"] = next.into();
            }
        }
        let kind = serde_json::to_value(update.kind)?;
        let text = crate::services::fleet::fleet_messages::build(
            kind.as_str().unwrap(),
            &[entry],
            (self.lookup)(recipient).is_none_or(|row| row["isWakeTarget"] != true),
        )?;
        (self.send)(recipient.into(), text).await?;
        if let (Some(state), Some((session, signature))) = (&self.replacements, &signature) {
            // It arrived: failing to note that must not repeat it.
            if let Err(error) = state.record_signature(session, signature) {
                eprintln!("a delivered remote wake could not be recorded: {error}");
            }
        }
        Ok(())
    }
}
pub(crate) struct Observer {
    pub task: tokio::task::JoinHandle<Result<()>>,
    stop: tokio::sync::watch::Sender<bool>,
}
impl Observer {
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }
}
/// What remote dispatch's origin side started: the receipt observer, the
/// origin itself and, with a configured pairing, the paired workers.
pub(crate) struct Started {
    pub observer: Option<Observer>,
    pub origin: Option<Arc<Origin>>,
    pub paired: Option<Arc<super::paired::Paired>>,
}

pub(crate) fn install(
    registrar: &mut Registrar,
    services: &crate::services::Services,
    paired_target: Option<super::paired::Target>,
    routes: Routes,
) -> Result<Started> {
    let started = install_origin(registrar, services, paired_target, routes)?;
    // A configured workers-only pairing answers this itself (Paired::install);
    // without one the method still exists and says none is configured.
    if !services.host.control_plane_only {
        registrar.fallback_handler(methods::FLEET_DISPATCH_TARGETS,|_,_|async{Ok(serde_json::json!({"targets":[],"linkedButNotEnabled":[],"note":"No workers-only pairing is configured."}))});
    }
    Ok(started)
}
fn install_origin(
    registrar: &mut Registrar,
    services: &crate::services::Services,
    paired_target: Option<super::paired::Target>,
    routes: Routes,
) -> Result<Started> {
    let nothing = || Started {
        observer: None,
        origin: None,
        paired: None,
    };
    let options = &services.host;
    let hub = services.handle.clone();
    let Some(directory) = options.config_dir.clone() else {
        return Ok(nothing());
    };
    let delivery = if let Some(delivery) = options.remote_dispatch_delivery.clone() {
        delivery
    } else if let Some(fleet) = &services.fleet_delivery {
        Arc::new(NativeDelivery {
            lookup: services.local_lookup(),
            replacements: services.replacements.clone(),
            send: fleet.messages(),
            workflow: services.workflow_runtime.clone(),
            lookout: services
                .lookout
                .clone()
                .zip(services.lookout_reports.clone()),
        })
    } else {
        return Ok(nothing());
    };
    let origin = Origin::open(directory, hub.clone(), Arc::new(routes.clone()), delivery)?;
    origin.set_chat_items(services.chat_items.clone());
    origin.observer_ready(false);
    let waiting = origin.clone();
    services
        .wanted
        .add("the work on linked machines", move || Ok(waiting.waiting()));
    let paired = super::paired::Paired::install(
        registrar,
        services,
        paired_target,
        origin.clone(),
        routes.clone(),
        hub.clone(),
    )?;
    let proxies = services.remote_proxy_snapshots.clone();
    let workflow = services.workflow_runtime.clone();
    let started_origin = origin.clone();
    let (stop, mut stopping) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move {
        tokio::select! {_=stopping.changed()=>return Ok(()),ready=hub.ready()=>{ready?;}}
        let client = Client::connect_service(&hub).await?;
        let mut events = client.events();
        client
            .topics(BTreeSet::from([
                "agent.dispatch.update".into(),
                "sessions.snapshot".into(),
            ]))
            .await?;
        for record in origin
            .records()
            .iter()
            .filter(|record| record.local_session_id.is_some())
        {
            let _ = super::paired::project_snapshot(
                record,
                &serde_json::json!({"status":workspacer_kernel::SessionStatus::Starting,"connectionState":"offline"}),
                &proxies,
                workflow.as_deref(),
                &hub,
            )
            .await;
            let _ =
                super::paired::project_retained(record, &proxies, workflow.as_deref(), &hub).await;
            let _ = super::paired::mark_offline(record, &proxies, &hub).await;
        }
        origin.observer_ready(true);
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        let mut connected = BTreeSet::new();
        // What a peer said it has to report is fetched beside this loop: the
        // others do not wait for a slow link.
        let mut fetches = tokio::task::JoinSet::new();
        let mut away: BTreeMap<String, Instant> = BTreeMap::new();
        let mut ticks = 0u32;
        loop {
            tokio::select! {biased;
                _=stopping.changed()=>{
                    // One under way may arrive, and would be told again.
                    let _=tokio::time::timeout(CLOSING,async{while fetches.join_next().await.is_some(){}}).await;
                    client.close();return Ok(())
                }
                Some(_)=fetches.join_next(),if !fetches.is_empty()=>{}
                event=events.recv()=>match event{Ok(event)=>{if event.topic=="sessions.snapshot"{if let Some(snapshot)=&event.data&& let Some(record)=origin.records().iter().find(|record|record.peer==event.hub&&record.session_id.as_ref().is_some_and(|id|crate::services::sessions::row::SessionRow::new(snapshot).id_wire()==Some(id.as_str()))){let _=super::paired::project_snapshot(record,snapshot,&proxies,workflow.as_deref(),&hub).await;}}else if let Some(id)=origin.nudged(&event) {let origin=origin.clone();fetches.spawn(async move{if let Err(error)=origin.fetch(&id).await{eprintln!("remote dispatch receipt retained: {error:#}");}});}else {if let Err(error)=origin.update(&event).await{eprintln!("remote dispatch receipt retained: {error}");}
                if let Some(record)=origin.records().iter().find(|record|record.peer==event.hub&&event.data.as_ref().is_some_and(|data|data["dispatchId"]==record.dispatch_id)){let _=super::paired::project_retained(record,&proxies,workflow.as_deref(),&hub).await;}}},Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>{connected.clear();},Err(_)=>anyhow::bail!("remote dispatch observer disconnected")},
                _=tick.tick()=>{
                    ticks=ticks.wrapping_add(1);
                    let peers=routes.peers();let linked:BTreeSet<String>=peers.iter().map(|peer|peer.name.clone()).collect();let active:BTreeSet<String>=peers.into_iter().filter(|peer|peer.connected).map(|peer|peer.name).collect();
                    for peer in &active{if (!connected.contains(peer)||origin.records().iter().any(|record|record.peer==*peer&&record.state=="open"))&& let Err(error)=origin.reconcile(peer).await{eprintln!("remote dispatch reconciliation deferred: {error}");}}
                    for peer in &active{
                        if connected.contains(peer)&&!ticks.is_multiple_of(SWEEP_TICKS){continue}
                        let (origin,peer)=(origin.clone(),peer.clone());
                        fetches.spawn(async move{if let Err(error)=origin.sweep(&peer).await{eprintln!("remote dispatch sweep deferred: {error:#}");}});
                    }
                    away.retain(|peer,_|!active.contains(peer));
                    for peer in origin.records().into_iter().filter(|record|record.follows&&record.state=="open"&&!active.contains(&record.peer)).map(|record|record.peer).collect::<BTreeSet<_>>(){
                        if away.entry(peer.clone()).or_insert_with(Instant::now).elapsed()>=OUT_OF_REACH&&let Err(error)=origin.out_of_reach(&peer,linked.contains(&peer)).await{eprintln!("remote dispatch owners not told of the link: {error:#}");}
                    }
                    for peer in active.difference(&connected){for record in origin.records().iter().filter(|record|record.peer==*peer&&record.local_session_id.is_some()){if let Some(session)=&record.session_id&& let Ok(snapshot)=routes.forward(peer,methods::SESSIONS_SNAPSHOT,serde_json::json!({"sessionId":session})).await{let _=super::paired::project_snapshot(record,&snapshot,&proxies,workflow.as_deref(),&hub).await;}}}
                for peer in connected.difference(&active){for record in origin.records().iter().filter(|record|record.peer==*peer&&record.local_session_id.is_some()){let _=super::paired::mark_offline(record,&proxies,&hub).await;}}
                connected=active;
                }
            }
        }
    });
    Ok(Started {
        observer: Some(Observer { task, stop }),
        origin: Some(started_origin),
        paired,
    })
}
