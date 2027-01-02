//! The runtime thread's body: build the services, accept connections and
//! drive the [`Core`] until shutdown.
use super::broker::{Core, Peer};
use super::*;
use crate::auth::Credential;

/// What [`Hub::start`] built from the options before the runtime thread
/// existed, so that a bad MCP policy fails `start` itself.
pub(super) struct Prepared {
    pub(super) mcp_access: Option<Arc<crate::mcp::access::Policy>>,
}

pub(super) async fn run(
    mut options: Options,
    prepared: Prepared,
    handle: Handle,
    mut commands: mpsc::Receiver<Command>,
    mut stop: oneshot::Receiver<()>,
    status: &watch::Sender<Status>,
) -> Result<()> {
    let startup = Instant::now();
    if options.plugins_dir.is_some() && options.listen.is_none() {
        bail!("external plugins require a configured bus listener");
    }
    let listener = match options.listen {
        Some(addr) => Some(tokio::net::TcpListener::bind(addr).await?),
        None => None,
    };
    let address = listener.as_ref().map(|l| l.local_addr()).transpose()?;
    let mcp_listener = match options.mcp_listen {
        Some(address) => Some(tokio::net::TcpListener::bind(address).await?),
        None => None,
    };
    let mcp_address = mcp_listener.as_ref().map(|l| l.local_addr()).transpose()?;
    let trusted_hosts = crate::server::policy::TrustedHosts::parse(&options.trusted_hosts)?;
    let mut registrar = std::mem::take(&mut options.registrar);
    let plugin_tokens = std::mem::take(&mut options.plugins);
    #[cfg(test)]
    let after_services = options.test_after_services.take();
    // Every shared service is built once, in data-flow order; then each
    // context installs its handlers on the registrar (see `services`), before
    // admission opens.
    #[cfg_attr(not(test), allow(unused_mut))]
    let mut services = crate::services::Services::build(
        options,
        handle.clone(),
        crate::services::Endpoints {
            address,
            mcp_address,
            trusted_hosts: trusted_hosts.clone(),
        },
    )?;
    let running = crate::services::install(&mut registrar, &services).await?;
    #[cfg(test)]
    if let Some(configure) = after_services {
        configure(&mut registrar, &mut services);
    }
    let crate::services::Running {
        file_watches,
        mut filewatch_task,
        thresholds,
        mut threshold_task,
        mut session_task,
        mut work_queue_task,
        mut jobs_task,
        analytics_watcher,
        library_watcher,
        topology,
    } = running;
    let crate::services::topology::Running {
        mut nodes_owner,
        mut push_observer,
        mut remote_observer,
        mut federation,
        quiescence,
        quiescence_task: sampler_task,
        idle_host,
        keep_awake,
        mut relay_owner,
        remote,
        upstream_caller,
        session_moves: _session_moves,
    } = topology;
    let mut quiescence_task = Some(sampler_task);
    let session_open = services.session_open();
    let live_streams = services.live_streams.clone();
    let mut live_stream_task = live_streams.clone().map(|streams| {
        let handle = handle.clone();
        tokio::spawn(async move {
            handle.ready().await?;
            streams.run(handle).await
        })
    });
    // Completions a handoff journal recorded go to the manager that owns the
    // fleet now (fleet::install settled every open handoff).
    if let (Some(wakes), Some(state)) = (&services.wakes, &services.replacements) {
        for operation in state.records() {
            wakes.recover_handoff(&operation);
        }
    }
    let mut wake_task = services.wakes.clone().map(|wakes| {
        let handle = handle.clone();
        tokio::spawn(async move {
            handle.ready().await?;
            wakes.run().await
        })
    });
    let report_task = services.lookout_reports.clone().map(|reports| {
        let handle = handle.clone();
        tokio::spawn(async move {
            if handle.ready().await.is_ok() {
                reports.run().await;
            }
        })
    });
    if let Some(coordinator) = &services.spawn_coordinator
        && let Err(error) = coordinator.recover_tracking().await
    {
        eprintln!("acknowledged launch bookkeeping remains pending: {error}");
    }
    let remote_receiver = remote.receiver.clone();
    let remote_sweeper = remote_receiver
        .clone()
        .map(|receiver| tokio::spawn(receiver.run()));
    let mut library_task = library_watcher.clone().map(|watcher| {
        let hub = handle.clone();
        tokio::spawn(async move { watcher.run(hub).await })
    });
    let mut analytics_task = analytics_watcher.clone().map(|watcher| {
        let hub = handle.clone();
        tokio::spawn(async move { watcher.run(hub).await })
    });
    let (release, mut releases) = mpsc::unbounded_channel();
    let options = services.host.clone();
    let plugin_manager = options.plugins_dir.clone().map(|directory| {
        let mut manager = crate::plugins::Manager::new(
            directory,
            handle.clone(),
            format!(
                "ws://{}/bus",
                crate::net_address::dial_addr(address.unwrap())
            ),
        );
        manager.set_stream_logs(options.plugins_stream_logs);
        manager.set_sidecar_node(options.sidecar_node.clone());
        Arc::new(tokio::sync::Mutex::new(manager))
    });
    let plugin_routes = plugin_manager
        .as_ref()
        .map(|manager| {
            crate::plugins::http::router_with_policy(
                manager.clone(),
                crate::plugins::http::HttpOptions {
                    host_token: options.token.clone(),
                    scoped_tokens: options.scoped_tokens.clone(),
                    plugin_origin: options.plugin_origin.clone(),
                    examples_dir: options.plugin_examples_dir.clone(),
                },
                crate::server::policy::Policy::shared(address.unwrap().ip(), trusted_hosts.clone()),
            )
        })
        .transpose()?;
    if let (Some(destination), Some(examples)) =
        (&options.plugins_dir, &options.plugin_examples_dir)
    {
        crate::plugins::install::seed_bundled(destination, examples)?;
    }
    let (plugin_catalog_ready, plugin_catalog_wait) = watch::channel(false);
    registrar.enter(crate::services::namespaces::Context::Runtime);
    if let Some(manager) = &plugin_manager {
        crate::plugins::handlers(&mut registrar, manager.clone());
        // plugins.tools is owned here, not by plugins::handlers: it waits for
        // the boot catalog so an early caller never sees an empty tool list.
        let manager = manager.clone();
        registrar.handler("plugins.tools", move |_, _| {
            let manager = manager.clone();
            let mut ready = plugin_catalog_wait.clone();
            async move {
                ready
                    .wait_for(|ready| *ready)
                    .await
                    .map_err(|_| anyhow!("plugin catalog initialization stopped"))?;
                Ok(manager.lock().await.tools())
            }
        });
    } else {
        registrar.handler("plugins.tools", |_, _| async { Ok(json!([])) });
    }
    registrar.leave();
    let mcp_ready = Arc::new(AtomicBool::new(false));
    let mut plugin_boot = plugin_manager.clone().map(|manager| {
        let handle = handle.clone();
        tokio::spawn(async move {
            handle.ready().await?;
            for error in manager.lock().await.load().await {
                eprintln!("plugin load: {error}");
            }
            plugin_catalog_ready.send_replace(true);
            anyhow::Ok(())
        })
    });
    let mut mcp_task = mcp_listener.map(|listener| {
        let hub = handle.clone();
        let token = options.token.clone();
        let store = options.scoped_tokens.clone();
        let ready = mcp_ready.clone();
        let trusted_hosts = options.trusted_hosts.clone();
        let upstream = upstream_caller.clone();
        let access = prepared
            .mcp_access
            .clone()
            .expect("MCP policy initialized before runtime");
        tokio::spawn(async move {
            crate::mcp::serve(
                listener,
                hub,
                token,
                store,
                ready,
                trusted_hosts,
                upstream,
                access,
            )
            .await
        })
    });
    let mut server = listener.map(|listener| {
        let listen = crate::server::Listen {
            token: options.token.clone(),
            scoped_tokens: options.scoped_tokens.clone(),
            legacy: options.legacy_token_links.unwrap_or_else(|| {
                crate::server::LegacyLinks::configured(options.config_dir.as_deref())
            }),
            tls: options.tls.clone(),
            behind_proxy: options.behind_proxy,
            idle: idle_host.as_ref().map(|(owner, _)| owner.clone()),
        };
        let handle = handle.clone();
        let plugins = plugin_routes;
        tokio::spawn(async move {
            crate::server::serve(listener, handle, listen, plugins, trusted_hosts).await
        })
    });
    let provider_utilities = services.provider_utilities.clone();
    let mut provider_utilities_task = provider_utilities.clone().map(|service| {
        let handle = handle.clone();
        tokio::spawn(async move {
            handle.ready().await?;
            service.run().await
        })
    });
    let mut core = Core {
        federation: federation.routes(),
        peers: HashMap::new(),
        providers: BTreeMap::new(),
        missing_reported: BTreeSet::new(),
        pending: HashMap::new(),
        demand_counts: BTreeMap::new(),
        seq: 0,
        event_seq: 0,
        options,
        services,
        registrar,
        remote,
        plugins: plugin_tokens,
        mcp_ready,
        jobs: tokio::task::JoinSet::new(),
        last_revalidation: Instant::now(),
        tokens_read: None,
    };
    tracing::info!(
        stage = "ready",
        elapsed_ms = startup.elapsed().as_millis() as u64,
        "hub startup"
    );
    status.send_replace(Status::Ready {
        address,
        mcp_address,
    });
    let result;
    let mut stopping = false;
    let mut plugin_stop: Option<tokio::task::JoinHandle<Result<()>>> = None;
    loop {
        tokio::select! {
            biased;
            _ = &mut stop, if !stopping => {
                stopping = true;
                let manager = plugin_manager.clone();
                let receiver = remote_receiver.clone();
                let paired = core.remote.paired.clone();
                plugin_stop = Some(tokio::spawn(async move {
                    if let Some(paired) = paired { paired.close().await; }
                    if let Some(receiver) = receiver { receiver.close().await; }
                    if let Some(manager) = manager { manager.lock().await.stop().await?; }
                    Ok(())
                }));
            }
            relayed = async { (&mut relay_owner.as_mut().unwrap().task).await }, if relay_owner.is_some() => {
                result=match relayed{Ok(Ok(()))=>Err(anyhow!("provider relay stopped unexpectedly")),Ok(Err(error))=>Err(error),Err(error)=>Err(error.into())};
                if let Some(owner)=relay_owner.take(){owner.stop();if let Some(task)=owner.caller_task{let _=task.await;}}break;
            }
            nodes = async { (&mut nodes_owner.as_mut().unwrap().task).await }, if nodes_owner.is_some() => {
                result=match nodes{Ok(Ok(()))=>Err(anyhow!("node supervisor stopped unexpectedly")),Ok(Err(error))=>Err(error),Err(error)=>Err(error.into())};nodes_owner=None;break;
            }
            pushed = async { (&mut push_observer.as_mut().unwrap().task).await }, if push_observer.is_some() => {
                eprintln!("push: observer disabled after exit: {:?}",pushed);push_observer=None;
            }
            observed = async { (&mut remote_observer.as_mut().unwrap().task).await }, if remote_observer.is_some() => {
                result = match observed { Ok(Ok(())) => Err(anyhow!("remote dispatch observer stopped unexpectedly")), Ok(Err(error)) => Err(error), Err(error) => Err(error.into()) };
                remote_observer = None; break;
            }
            provider_utilities_result=async{provider_utilities_task.as_mut().unwrap().await},if provider_utilities_task.is_some()=>{
                result=match provider_utilities_result{Ok(Ok(()))=>Err(anyhow!("provider readiness observer stopped unexpectedly")),Ok(Err(error))=>Err(error),Err(error)=>Err(error.into())};provider_utilities_task=None;break;
            }
            stream_result=async{live_stream_task.as_mut().unwrap().await},if live_stream_task.is_some()=>{
                result=match stream_result{Ok(Ok(()))=>Err(anyhow!("live stream observer stopped unexpectedly")),Ok(Err(error))=>Err(error),Err(error)=>Err(error.into())};
                live_stream_task=None;break;
            }
            wake_result=async{wake_task.as_mut().unwrap().await},if wake_task.is_some()=>{
                result=match wake_result{Ok(Ok(()))=>Err(anyhow!("fleet wake observer stopped unexpectedly")),Ok(Err(error))=>Err(error),Err(error)=>Err(error.into())};
                wake_task=None;break;
            }
            analytics_result=async{analytics_task.as_mut().unwrap().await},if analytics_task.is_some()=>{
                result=match analytics_result{Ok(Ok(()))=>Err(anyhow!("analytics observer stopped unexpectedly")),Ok(Err(error))=>Err(error),Err(error)=>Err(error.into())};
                analytics_task=None;break;
            }
            library_result=async{library_task.as_mut().unwrap().await},if library_task.is_some()=>{
                result=match library_result{Ok(Ok(()))=>Err(anyhow!("library observer stopped unexpectedly")),Ok(Err(error))=>Err(error),Err(error)=>Err(error.into())};
                library_task=None;break;
            }
            filewatch_result=async{filewatch_task.as_mut().unwrap().await},if filewatch_task.is_some()=>{
                result=match filewatch_result{Ok(Ok(()))=>Err(anyhow!("file watcher stopped unexpectedly")),Ok(Err(error))=>Err(error),Err(error)=>Err(error.into())};
                filewatch_task=None;break;
            }
            threshold_result=async{threshold_task.as_mut().unwrap().await},if threshold_task.is_some()=>{
                result=match threshold_result{Ok(Ok(()))=>Err(anyhow!("threshold observer stopped unexpectedly")),Ok(Err(error))=>Err(error),Err(error)=>Err(error.into())};
                threshold_task=None;break;
            }
            quiescence_result=async{quiescence_task.as_mut().unwrap().await},if quiescence_task.is_some()=>{
                result=match quiescence_result{Ok(Ok(()))=>Err(anyhow!("quiescence sampler stopped unexpectedly")),Ok(Err(error))=>Err(error),Err(error)=>Err(error.into())};
                quiescence_task=None;break;
            }
            stopped = async { plugin_stop.as_mut().unwrap().await }, if plugin_stop.is_some() => {
                result = stopped.map_err(anyhow::Error::from).and_then(|result| result);
                plugin_stop = None;
                break;
            }
            loaded = async { plugin_boot.as_mut().unwrap().await }, if plugin_boot.is_some() => {
                plugin_boot = None;
                if let Err(error) = loaded.map_err(anyhow::Error::from).and_then(|result| result) { result = Err(error); break; }
            }
            jobs_result = async { jobs_task.as_mut().unwrap().await }, if jobs_task.is_some() => {
                result = match jobs_result { Ok(Ok(())) => Err(anyhow!("job scheduler stopped unexpectedly")), Ok(Err(e)) => Err(e), Err(e) => Err(e.into()) };
                jobs_task = None; break;
            }
            queue_result = async { work_queue_task.as_mut().unwrap().await }, if work_queue_task.is_some() => {
                result = match queue_result { Ok(Ok(())) => Err(anyhow!("work queue stopped unexpectedly")), Ok(Err(e)) => Err(e), Err(e) => Err(e.into()) };
                work_queue_task = None; break;
            }
            mcp_result = async { mcp_task.as_mut().unwrap().await }, if mcp_task.is_some() => {
                result = match mcp_result { Ok(Ok(())) => Err(anyhow!("MCP listener stopped unexpectedly")), Ok(Err(e)) => Err(e), Err(e) => Err(e.into()) };
                mcp_task = None; break;
            }
            session_result = async { session_task.as_mut().unwrap().await }, if session_task.is_some() => {
                result = match session_result { Ok(Ok(())) => Err(anyhow!("session observer stopped unexpectedly")),
                    Ok(Err(e)) => Err(e), Err(e) => Err(e.into()) };
                session_task = None; break;
            }
            Some(id) = releases.recv() => core.disconnect(id),
            _ = tokio::time::sleep_until(core.next_sweep().into()) => core.sweep(),
            Some(completed) = core.jobs.join_next() => {
                if let Ok((key, result)) = completed { core.finish(key, result); }
                // A panicked handler's caller expires at the bounded deadline;
                // an aborted one's call was already answered or let go.
            }
            server_result = async { server.as_mut().unwrap().await }, if server.is_some() => {
                result = match server_result { Ok(Ok(())) => Err(anyhow!("hub listener stopped unexpectedly")),
                    Ok(Err(e)) => Err(e), Err(e) => Err(e.into()) };
                server = None; break;
            }
            Some(command) = commands.recv() => match command {
                Command::BeginLaunch(caller,session,plugin,reply)=>{let _=reply.send(core.begin_launch(&caller,session,plugin));}
                Command::CheckLaunch(permit,finish,reply)=>{let _=reply.send(core.check_launch(&permit,finish));}
                Command::PluginTokenMatches(token,id,reply) => {
                    let matches=core.plugins.get(&token).is_some_and(|(plugin,_)| plugin==&id);
                    let _=reply.send(matches);
                }
                Command::Plugin {token, identity, reply} => {
                    let active:Vec<_>=core.peers.iter().filter(|(_,p)|matches!(p.identity.kind,Kind::Plugin {..}) && p.credential.as_ref()==Some(&crate::auth::Credential::Bearer(token.clone()))).map(|(id,_)|*id).collect();
                    for id in active{core.disconnect(id);}
                    core.plugins.remove(&token);
                    if let Some((id,provides))=identity {
                        let prefix=format!("{id}.");let provides=provides.into_iter().filter(|p|p.starts_with(&prefix)&&p!=&prefix&&(!p[prefix.len()..].contains('*')||p==&(prefix.clone()+"*"))).collect();
                        core.plugins.insert(token,(id,provides));
                    }
                    let _=reply.send(Ok(()));
                }
                Command::LiveStream(delivery) => {
                    if let Some(event)=core.services.live_streams.as_ref().and_then(|streams|streams.accept_delivery(delivery)){core.publish(event);}
                }
                Command::Publish(event) => core.publish(event),
                Command::Connect(credentials, mode, reply) => {
                    let facade_access=match &mode{ConnectMode::EphemeralFacade(lease)=>Some(lease.clone()),_=>None};
                    let local_facade=matches!(&mode,ConnectMode::Facade);
                    let internal=matches!(&mode,ConnectMode::Service|ConnectMode::Delegated(..));
                    let (delegated,ticket_decider)=match &mode{ConnectMode::Delegated(_,scope,decider)=>(Some(*scope),Some(decider.clone()).filter(|name|!name.is_empty())),_=>(None,None)};
                    let hello_identity=matches!(&mode,ConnectMode::UserIdentity);
                    let now=chrono::Utc::now().timestamp_millis();
                    if core.peers.len() >= MAX_CONNECTIONS { let _ = reply.send(Err(anyhow!("too many connections"))); continue; }
                    let mut identity = match mode{ConnectMode::Delegated(identity,_,_)=>identity,ConnectMode::EphemeralFacade(lease)=>match lease.identity(){Ok(identity)=>identity,Err(error)=>{let _=reply.send(Err(error));continue;}},_=>Identity::host(&core.options.token)};
                    let mut credential = None;
                    if let Some((presented, mut federated)) = credentials {
                        let bearer = match &presented { Credential::Bearer(token) => Some(token), Credential::DeviceKey(_) => None };
                        if let Some((plugin_id, provides)) = bearer.and_then(|token| core.plugins.get(token)) {
                            identity.kind = Kind::Plugin { id:plugin_id.clone(), provides:provides.clone() };
                            credential = Some(presented.clone());
                        } else if bearer.is_none_or(|token| !crate::auth::credential_eq(&core.options.token,token) || token.is_empty()) {
                            let record = core.options.scoped_tokens.as_ref().and_then(|path| presented.find(&crate::auth::load(path).ok()?).cloned());
                            // A credential the owner bound to a linked hub is that Peer's
                            // whichever way it connects: leaving out `peer=1` does not make
                            // its holder a local client.
                            match record { Some(record) => { federated |= record.peer_link().is_some(); identity.kind = Kind::Scoped(record); credential = Some(presented.clone()); },
                                None => { let _ = reply.send(Err(anyhow!("unauthorized"))); continue; } }
                        }
                        identity.token_id = presented.id(); identity.federated = federated;
                    }
                    if local_facade && (identity.scope()!="operator"||!identity.plugin_id().is_empty()||identity.federated){let _=reply.send(Err(anyhow!("facade delegation requires an operator credential")));continue;}
                    core.seq += 1; let id = core.seq;
                    let (reliable, rx) = mpsc::channel(256);
                    let (events, erx) = mpsc::channel(core.options.event_buffer);
                    let (closed, closing) = watch::channel(false);
                    let close_code=Arc::new(AtomicU16::new(0));let network=Arc::new(AtomicBool::new(false));let (close_done,done)=watch::channel(false);
                    let desynced = Arc::new(Mutex::new(BTreeSet::new()));
                    let hello = Frame { provider_caller:hello_identity.then(||identity.provider_caller(id)),caller_context_version:if hello_identity{1}else{0},hub_protocol:crate::protocol::HUB_PROTOCOL,version:crate::version::current().into(),scope:identity.scope().into(), methods:identity.methods(), spawn_full_access:identity.may_call("launch.spawn"), sleeps_when_idle:core.options.server_mode.is_some(), sends_once:true, ..Frame::op("hello") };
                    let link = identity.federated;
                    core.peers.insert(id, Peer { facade_access,identity, credential, local_facade,delegated,ticket_decider,wants_caller_context:false, close_code:close_code.clone(),network:network.clone(),close_done:done,internal, activity_seq:1, last_active_ms:now, last_interaction_ms:now, reports_interaction:false, reliable, events, closed, topics: vec![], demand: vec![], held_demand:BTreeSet::new(), desynced: desynced.clone() });
                    core.send(id, hello);
                    let _ = reply.send(Ok(Connection { close_code,network,close_done,id, handle: handle.clone(), reliable: rx, events: erx, desynced,
                        desync_frames: VecDeque::new(), link, closed: closing, release: release.clone() }));
                }
                Command::ProviderConnection(method,reply)=>{let _=reply.send(core.providers.get(&method).copied());}
                Command::EvictProvider(method,expected,reply)=>{
                    let matched=core.providers.get(&method).copied()==Some(expected);
                    if matched{core.disconnect(expected);}
                    let _=reply.send(matched);
                }
                Command::MachineStop(reply) => {
                    let ids:Vec<_>=core.peers.iter().filter(|(id,peer)|!peer.internal&&peer.identity.plugin_id().is_empty()&&!core.providers.values().any(|owner|owner==*id)).map(|(id,_)|*id).collect();
                    let mut waiting=Vec::new();
                    for id in ids {
                        if let Some(peer)=core.peers.get(&id){peer.close_code.store(4001,Ordering::Release);if peer.network.load(Ordering::Acquire){waiting.push(peer.close_done.clone());}}
                        core.disconnect(id);
                    }
                    let _=reply.send(waiting);
                }
                Command::QuiescenceClients(reply) => {
                    let mut clients:Vec<_>=core.peers.iter().map(|(id,peer)|crate::services::topology::quiescence::ClientInfo {
                        connection_id:*id,
                        label:if !peer.identity.plugin_id().is_empty(){format!("plugin {}",peer.identity.plugin_id())}else if peer.internal{"the hub's own loopback client".into()}else if peer.identity.authenticated_host(){"operator client".into()}else{format!("{}-tier client",peer.identity.scope())},
                        activity_seq:peer.activity_seq,
                        idle_active_ms:if peer.reports_interaction{peer.last_interaction_ms}else{peer.last_active_ms},
                        provider:core.providers.values().any(|owner|owner==id),
                        plugin:!peer.identity.plugin_id().is_empty(),internal:peer.internal,
                    }).collect();
                    clients.sort_by_key(|client|client.connection_id);
                    let _=reply.send(clients);
                }
                Command::RegisteredHandlers(reply) => {
                    let _ = reply.send(core.registrar.registered_methods().map(|(method, site)| (method.to_owned(), site.to_string())).collect());
                }
                Command::RegisteredContexts(reply) => {
                    let _ = reply.send(core.registrar.registered_contexts().map(|(method, context)| (method.to_owned(), context)).collect());
                }
                Command::Health(reply) => {
                    let names: BTreeSet<_> = core.providers.keys().chain(core.registrar.methods()).cloned().collect();
                    let _ = reply.send(json!({"status":"ok", "version":crate::version::current(), "subscribers":core.peers.len(), "methods":names.len(), "methodNames":names,"launchReady":core.launch_ready(),"mcpReady":core.mcp_ready.load(Ordering::Acquire)}));
                }
                Command::Frame(id, frame) => core.frame(id, *frame),
            }
        }
    }
    // The actor no longer pumps requests. Cancel queued replies before joining
    // observers: one may still be awaiting its startup Connect acknowledgement.
    // Plugin shutdown above deliberately retains the pumping actor until done.
    // Sessions the closing hub/app takes down must stay open (Paused).
    if let Some(open) = &session_open {
        open.begin_close();
    }
    // Nor did they finish, or end, for whoever waits to hear of them.
    if let Some(wakes) = &core.services.wakes {
        wakes.begin_close();
    }
    if let Some(thresholds) = &thresholds {
        thresholds.close();
    }
    close_command_channel(commands).await;
    if let Some(service) = &core.services.workflow_artifacts {
        service.close().await;
    }
    if let Some(service) = provider_utilities {
        service.close();
    }
    if let Some(task) = provider_utilities_task {
        let _ = task.await;
    }
    if let Some(streams) = live_streams {
        streams.close();
    }
    if let Some(task) = live_stream_task {
        let _ = task.await;
    }
    if let Some(terminals) = &core.services.terminals {
        terminals.close().await;
    }
    if let Some(browsers) = &core.services.browsers {
        browsers.close().await;
    }
    if let Some(boards) = &core.services.boards {
        boards.close();
    }
    if let Some(watcher) = analytics_watcher {
        watcher.close();
    }
    if let Some(task) = analytics_task {
        let _ = task.await;
    }
    if let Some(watcher) = library_watcher {
        watcher.close();
    }
    if let Some(task) = library_task {
        let _ = task.await;
    }
    if let Some(watches) = file_watches {
        watches.close();
    }
    if let Some(task) = filewatch_task {
        let _ = task.await;
    }
    if let Some(thresholds) = thresholds {
        thresholds.close();
    }
    if let Some(task) = threshold_task {
        let _ = task.await;
    }
    quiescence.close();
    if let Some(task) = quiescence_task {
        let _ = task.await;
    }
    if let Some(owner) = keep_awake {
        owner.close().await;
    }
    if let Some((owner, task)) = idle_host {
        owner.close();
        let _ = task.await;
    }
    if let Some(owner) = relay_owner {
        owner.stop();
        let _ = owner.task.await;
        if let Some(task) = owner.caller_task {
            let _ = task.await;
        }
    }
    if let Some(owner) = nodes_owner {
        owner.stop();
        let _ = owner.task.await;
    }
    if let Some(observer) = push_observer {
        observer.stop();
        let _ = observer.task.await;
    }
    if let Some(open) = session_open {
        open.close().await;
    }
    if let Some(observer) = remote_observer {
        observer.stop();
        // A delivery under way may arrive: cut off, it could not be told apart
        // from one that did not.
        let (abort, mut task) = (observer.task.abort_handle(), observer.task);
        if tokio::time::timeout(std::time::Duration::from_secs(4), &mut task)
            .await
            .is_err()
        {
            abort.abort();
            let _ = task.await;
        }
    }
    if let Some(receiver) = remote_receiver {
        receiver.begin_close();
    }
    if let Some(task) = remote_sweeper {
        let _ = task.await;
    }
    if let Some(task) = plugin_boot {
        task.abort();
        let _ = task.await;
    }
    if let Some(task) = plugin_stop {
        task.abort();
        let _ = task.await;
    }
    for peer in core.peers.values() {
        peer.closed.send_replace(true);
    }
    core.jobs.abort_all();
    while core.jobs.join_next().await.is_some() {}
    if let Some(wakes) = &core.services.wakes {
        wakes.close();
    }
    if let Some(task) = wake_task {
        let _ = task.await;
    }
    if let Some(reports) = &core.services.lookout_reports {
        reports.close();
    }
    if let Some(task) = report_task {
        let _ = task.await;
    }
    federation.shutdown().await;
    if let Some(task) = session_task {
        task.abort();
        let _ = task.await;
    }
    if let Some(coordinator) = &core.services.spawn_coordinator {
        coordinator.close().await;
    }
    if let Some(lifecycle) = &core.services.lifecycle {
        lifecycle.close().await;
    }
    // After whatever may still have said something.
    core.services.chat_items.close().await;
    if let Some(lookout) = core.services.lookout.clone() {
        let _ = tokio::task::spawn_blocking(move || lookout.flush()).await;
    }
    if let Some(task) = mcp_task {
        task.abort();
        let _ = task.await;
    }
    if let Some(task) = jobs_task {
        task.abort();
        let _ = task.await;
    }
    if let Some(task) = work_queue_task {
        task.abort();
        let _ = task.await;
    }
    if let Some(server) = server {
        server.abort();
        let _ = server.await;
    }
    result
}

/// Refuse new commands and drop every one already accepted, which fails its
/// waiting caller. `try_recv` is not enough: it reports an empty queue while a
/// sender has its slot but has not pushed yet, and that command, with the reply
/// its caller waits for, would then live as long as any `Handle` does.
pub(super) async fn close_command_channel(mut commands: mpsc::Receiver<Command>) {
    commands.close();
    while commands.recv().await.is_some() {}
    // Drop the receiver here as well, rather than retaining it during joins.
}
