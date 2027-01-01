//! Host-side observation and delivery for durable origin receipts.
use super::{Delivery, Origin, OriginRecord, Update};
use crate::{
    Registrar,
    client::Client,
    federation::Routes,
    services::{
        fleet::progress::Deliver, fleet::task_store::OwnerLookup,
        launch::agent_lifecycle::Operation,
    },
};
use anyhow::Result;
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use workspacer_kernel::methods;
struct NativeDelivery {
    lookup: OwnerLookup,
    replacements: Option<Arc<crate::services::fleet::manager_replacements::ReplacementState>>,
    send: Deliver,
    workflow: Option<Arc<crate::services::fleet::workflow_runtime::WorkflowRuntime>>,
}
impl Delivery for NativeDelivery {
    fn recipient<'a>(&'a self, owner: &'a str) -> Operation<'a, Option<String>> {
        Box::pin(async move {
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
        let entry = match &self.workflow {
            Some(workflow) => super::paired::result_entry(record, update, workflow)?,
            None => update.entry.clone(),
        };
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
        let kind = serde_json::to_value(update.kind)?;
        let mut text = crate::services::fleet::fleet_messages::build(
            kind.as_str().unwrap(),
            &[entry],
            (self.lookup)(recipient).is_none_or(|row| row["isWakeTarget"] != true),
        )?;
        if let (Some(workflow), Some(session)) = (&self.workflow, &record.local_session_id) {
            let history = workflow.tasks.snapshot()?;
            if let Some(task) = history.tasks.iter().find(|task| {
                task["attempts"].as_array().is_some_and(|attempts| {
                    attempts
                        .iter()
                        .any(|attempt| attempt["sessionId"] == *session)
                })
            }) {
                text.push_str("\n\n");
                text.push_str(&crate::services::fleet::workflow_runtime::instructions(
                    task,
                    &history.tasks,
                ));
            }
        }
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
        })
    } else {
        return Ok(nothing());
    };
    let origin = Origin::open(directory, hub.clone(), Arc::new(routes.clone()), delivery)?;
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
        loop {
            tokio::select! {biased;
                _=stopping.changed()=>{client.close();return Ok(())}
                event=events.recv()=>match event{Ok(event)=>{if event.topic=="sessions.snapshot"{if let Some(snapshot)=&event.data&& let Some(record)=origin.records().iter().find(|record|record.peer==event.hub&&record.session_id.as_ref().is_some_and(|id|crate::services::sessions::row::SessionRow::new(snapshot).id_wire()==Some(id.as_str()))){let _=super::paired::project_snapshot(record,snapshot,&proxies,workflow.as_deref(),&hub).await;}}else {if let Err(error)=origin.update(&event).await{eprintln!("remote dispatch receipt retained: {error}");}
                if let Some(record)=origin.records().iter().find(|record|record.peer==event.hub&&event.data.as_ref().is_some_and(|data|data["dispatchId"]==record.dispatch_id)){let _=super::paired::project_retained(record,&proxies,workflow.as_deref(),&hub).await;}}},Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>{},Err(_)=>anyhow::bail!("remote dispatch observer disconnected")},
                _=tick.tick()=>{
                    let peers=routes.peers();let active:BTreeSet<String>=peers.into_iter().filter(|peer|peer.connected).map(|peer|peer.name).collect();
                    for peer in &active{if (!connected.contains(peer)||origin.records().iter().any(|record|record.peer==*peer&&record.state=="open"))&& let Err(error)=origin.reconcile(peer).await{eprintln!("remote dispatch reconciliation deferred: {error}");}}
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
