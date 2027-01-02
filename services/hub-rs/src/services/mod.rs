//! Host-owned services, grouped by bounded context (see
//! `docs/architecture/domain-model.md`, sections 3, 4 and 6).
//!
//! Each context folder names what it owns in its module doc and has one
//! `install(&mut Registrar, &Services)` that registers its bus handlers;
//! [`namespaces`] says which method namespaces each context owns, and a test
//! holds every registration to it. `platform` is the shared technical kernel
//! and registers nothing.
//!
//! Startup is two explicit phases. [`Services::build`] constructs every
//! service more than one context (or the runtime) shares, once, in
//! data-flow order. Then [`install`] lets each context register its handlers
//! against those services. No install publishes a service for a later one.
pub mod accounts;
pub mod boards;
pub mod browser;
pub mod fleet;
pub mod launch;
#[cfg(test)]
mod layering;
pub mod namespaces;
pub mod platform;
pub mod scheduling;
pub mod sessions;
pub mod shell;
pub mod topology;
pub mod usage;
pub mod workspace;

/// Kept at the old path for the native app (`check_all`,
/// `resolve_spawn_binary`).
pub use launch::models;
/// Kept at the old path for the native app (`PowerProvider`).
pub use topology::machine_power;

use crate::{Handle, Options, Registrar};
use serde_json::Value;
use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, RwLock},
};

type Task = tokio::task::JoinHandle<anyhow::Result<()>>;
/// Session rows by id: the hub projection, or the paired-worker proxies.
pub(crate) use sessions::row::Rows;

/// The config directory of a hub that serves its own configuration: set, and
/// not a `--hub-only` control plane (the Fly hub), whose upstream worker
/// serves configuration through the provider relay.
pub(crate) fn configured_dir(options: &Options) -> Option<PathBuf> {
    options
        .config_dir
        .clone()
        .filter(|_| !options.control_plane_only)
}

/// What the bus server listens on, for the contexts that expose it.
pub(crate) struct Endpoints {
    pub address: Option<SocketAddr>,
    pub mcp_address: Option<SocketAddr>,
    pub trusted_hosts: crate::server::policy::TrustedHosts,
}

/// The shared service handles, built once by [`Services::build`] and given
/// by reference to every context's `install`.
///
/// A handle is here because another context or the runtime reads it; a
/// service only one context uses is built inside that context's install. Each
/// is `None` when this hub's configuration does not provide it (no config
/// directory, no engine, a control plane), exactly as before the split.
pub struct Services {
    /// The host configuration the hub started with.
    pub(crate) host: Arc<Options>,
    pub(crate) handle: Handle,
    pub(crate) endpoints: Endpoints,
    /// The hub's session projection, and paired workers' proxied rows.
    pub(crate) session_snapshots: Rows,
    pub(crate) remote_proxy_snapshots: Rows,
    /// Each context's facts about a session row, in a fixed order.
    pub(crate) enrichers: sessions::snapshots::SnapshotEnrichers,
    pub(crate) site_asks: Arc<browser::asks::Asks>,
    /// Where sessions went on, and where they came from.
    pub(crate) move_marks: Arc<topology::session_move::Marks>,
    /// Topology's provider relay curates with the central hub's layout.
    pub(crate) upstream_layout: Option<Arc<RwLock<Value>>>,

    // Shell
    pub(crate) config: Option<Arc<shell::config::Config>>,
    pub(crate) layout: Option<Arc<shell::layout::Layout>>,
    pub(crate) provider_utilities: Option<Arc<shell::provider_utilities::Service>>,

    // Fleet
    pub(crate) replacements: Option<Arc<fleet::manager_replacements::ReplacementState>>,
    /// How Fleet's own messages reach a session (with an engine).
    pub(crate) fleet_delivery: Option<Arc<fleet::delivery::FleetDelivery>>,
    pub(crate) workflow_runtime: Option<Arc<fleet::workflow_runtime::WorkflowRuntime>>,
    pub(crate) wakes: Option<Arc<fleet::wakes::Wakes>>,
    /// The Lookout's event log, notes and record (with a data directory).
    pub(crate) lookout: Option<Arc<fleet::lookout::Lookout>>,
    /// What the agents the Lookout started have to tell it.
    pub(crate) lookout_reports: Option<Arc<fleet::lookout::reports::Reports>>,
    pub(crate) workflow_artifacts: Option<Arc<fleet::workflow_artifacts::Service>>,
    /// Fleet behind the port Sessions owns.
    pub(crate) fleet_hooks: Arc<dyn sessions::fleet_hooks::FleetHooks>,

    // Launch
    pub(crate) lifecycle: Option<Arc<launch::agent_lifecycle::Lifecycle>>,
    pub(crate) spawn_coordinator: Option<Arc<launch::agent_spawn::SpawnCoordinator>>,
    /// How this hub runs a paired worker's launch (host-supplied, or the
    /// spawn coordinator's); Scheduling and Topology both read it.
    pub(crate) remote_execution: Option<Arc<dyn topology::remote_dispatch::Execution>>,
    /// The workers linked hubs dispatched here. Topology answers for them;
    /// Fleet reports to them.
    pub(crate) remote_receiver: Option<Arc<topology::remote_dispatch::Receiver>>,

    // Workspace
    pub(crate) pull_requests: Option<Arc<workspace::pull_requests::Service>>,
    pub(crate) worktrees: Option<Arc<workspace::worktrees::Worktrees>>,
    /// The issue tracker, which the session service watches too.
    pub(crate) tickets: Option<Arc<workspace::tickets::Service>>,
    pub(crate) ticket_proposals: Option<Arc<workspace::tickets::proposals::Proposals>>,
    /// The project notes agents share (Launch gives them to a session).
    pub(crate) memory: Option<Arc<workspace::memory::Memory>>,

    // Sessions
    /// Conversations started outside Workspacer (Sessions lists them, Launch
    /// continues one).
    pub(crate) outside: Option<Arc<sessions::outside::Outside>>,
    pub(crate) confirmed_controls: Arc<sessions::live_controls::ConfirmedControls>,
    pub(crate) view_sets: Option<sessions::ViewSets>,
    pub(crate) terminals: Option<Arc<sessions::terminals::Terminals>>,
    pub(crate) roster: sessions::roster::Sources,
    pub(crate) live_streams: Option<Arc<sessions::live_streams::LiveStreams>>,
    /// What each context drops when a session is deleted from History.
    pub(crate) forgetters: sessions::forget::Forgetters,
    /// What each drops of a linked machine's session (`hub:<name>/<id>`) when
    /// that is deleted there.
    pub(crate) linked_forgetters: sessions::forget::Forgetters,
    /// Which sessions each context still needs: they do not expire.
    pub(crate) wanted: sessions::wanted::Wanted,
    /// The way to the linked machines, once they are known.
    pub(crate) linked_machines: Arc<std::sync::OnceLock<crate::federation::Routes>>,

    /// What the hub adds to the sessions' chats.
    pub(crate) chat_items: Arc<sessions::chat_items::ChatItems>,

    // Browser
    pub(crate) browsers: Option<Arc<browser::Browsers>>,

    // Boards
    pub(crate) boards: Option<Arc<boards::Boards>>,

    // Scheduling
    pub(crate) work_queue: Option<Arc<scheduling::work_queue::WorkQueue>>,
    pub(crate) jobs: Option<scheduling::Jobs>,
}

impl Services {
    /// Build every shared service from the host configuration, in data-flow
    /// order: each step reads only what an earlier step built.
    pub(crate) fn build(
        mut host: Options,
        handle: Handle,
        endpoints: Endpoints,
    ) -> anyhow::Result<Self> {
        let configured = configured_dir(&host);
        let session_snapshots = host.session_snapshots.clone();
        let remote_proxy_snapshots = host.remote_proxy_snapshots.clone();
        let confirmed_controls = host.confirmed_controls.clone();
        let upstream_layout = host.upstream_layout.take().or_else(|| {
            host.provider_relay
                .as_ref()
                .is_some_and(|relay| relay.scope == crate::provider_relay::Scope::Full)
                .then(|| Arc::new(RwLock::new(Value::Null)))
        });

        // Shell: the shared config.yaml, the layout and provider utilities.
        let config = configured.as_ref().map(|directory| {
            Arc::new(shell::config::Config::open_after(
                directory.join("config.yaml"),
                host.config_dir_before_start.take(),
            ))
        });
        let layout = host.data_dir.as_ref().map(|directory| {
            Arc::new(shell::layout::Layout::open(
                Some(directory.join("layout.json")),
                handle.clone(),
            ))
        });
        let provider_utilities = match (&config, &host.home_dir) {
            (Some(config), Some(home)) => Some(shell::provider_utilities::Service::new(
                config.clone(),
                home.clone(),
                host.engine.clone(),
            )),
            _ => None,
        };

        // Fleet: manager replacement state, which owner lookups, the spawn
        // coordinator and the session service all read.
        let lineage = configured
            .as_ref()
            .map(|directory| fleet::open_lineage(directory))
            .transpose()?;

        // Workspace: the notes agents keep about a project, which a launch
        // opens with.
        let memory = match (&host.data_dir, &host.scoped_tokens, &config) {
            (Some(directory), Some(tokens), Some(config)) => Some(workspace::open_memory(
                directory,
                tokens.clone(),
                config.clone(),
            )),
            _ => None,
        };

        // Launch: the lifecycle journal and its MCP launch preparation.
        let (lifecycle, launch_preparation) =
            launch::open_lifecycle(&host, &handle, endpoints.mcp_address, memory.clone())?;

        // Snapshot enrichment, applied in this order: Launch's lifecycle,
        // then Fleet's replacement facts.
        let mut enrichers = sessions::snapshots::SnapshotEnrichers::default();
        if let Some(lifecycle) = &lifecycle {
            enrichers.register(lifecycle.clone());
        }
        if let Some(lineage) = &lineage {
            enrichers.register(lineage.state.clone());
        }
        // The site an agent waits to have allowed.
        let site_asks = Arc::<browser::asks::Asks>::default();
        enrichers.register(site_asks.clone());
        // The machine a session was moved to, or came from.
        let move_marks = Arc::<topology::session_move::Marks>::default();
        enrichers.register(move_marks.clone());
        let owner_lookup =
            sessions::snapshots::local_lookup(session_snapshots.clone(), enrichers.clone());

        // Workspace: worktrees (the spawn coordinator allocates them) and
        // pull request links (the session service enriches rows with them).
        let (worktrees, pull_requests) = match (&configured, &config) {
            (Some(directory), Some(config)) => (
                host.home_dir
                    .clone()
                    .map(|home| workspace::worktrees::Worktrees::new(home, config.clone())),
                // `pr.draft {generate}` writes with the titles' cheap model.
                Some(workspace::open_pull_requests(
                    directory,
                    config.clone(),
                    host.home_dir.clone(),
                    provider_utilities.clone().map(
                        |utilities| -> Arc<dyn workspace::pull_requests::create::DraftWriter> {
                            utilities
                        },
                    ),
                )),
            ),
            _ => (None, None),
        };
        // Tickets, and the changes to them that agents propose (the session
        // service tells an agent what the user decided).
        let (tickets, ticket_proposals) = match (&configured, &config, &pull_requests) {
            (Some(directory), Some(config), Some(pull_requests)) => {
                let (tickets, proposals) = workspace::open_tickets(
                    directory,
                    config.clone(),
                    host.home_dir.clone(),
                    pull_requests.credentials(),
                    sessions::snapshots::local_lookup(session_snapshots.clone(), enrichers.clone()),
                    handle.clone(),
                );
                (Some(tickets), Some(proposals))
            }
            _ => (None, None),
        };

        // Sessions: what Boards, Launch and Topology add to a chat.
        let chat_items = sessions::chat_items::ChatItems::open(
            host.engine.clone(),
            tickets.clone(),
            pull_requests.clone(),
        );

        // Fleet: dispatch records and the workflow runtime over them, wakes,
        // and workflow artifacts (with an engine).
        let workflow_runtime = match (&configured, &config) {
            (Some(directory), Some(config)) => Some(fleet::open_workflow_runtime(
                directory,
                config.clone(),
                lineage
                    .as_ref()
                    .map(|lineage| lineage.state.clone())
                    .expect("replacement state opens with the config directory"),
                owner_lookup.clone(),
            )?),
            _ => None,
        };
        let tasks = workflow_runtime
            .as_ref()
            .map(|workflow| workflow.tasks.clone());
        let fleet_delivery = host
            .engine
            .as_ref()
            .map(|_| fleet::delivery::FleetDelivery::new(lineage.clone()));
        let lookout_reports = (host.engine.is_some() && host.data_dir.is_some())
            .then(|| fleet::lookout::reports::Reports::open(host.data_dir.clone()));
        let wakes = host.engine.clone().map(|engine| {
            fleet::wakes::open(
                engine,
                owner_lookup.clone(),
                session_snapshots.clone(),
                enrichers.clone(),
                tasks.clone(),
                lineage.as_deref(),
                fleet_delivery.as_ref().expect("built with the engine"),
                configured.as_deref(),
                lookout_reports.clone(),
            )
        });
        let workflow_artifacts = match (&host.engine, &host.home_dir, &host.config_dir) {
            (Some(_), Some(home), Some(config_dir)) => Some(fleet::workflow_artifacts::open(
                home.clone(),
                config_dir.clone(),
                session_snapshots.clone(),
                lifecycle.clone(),
            )),
            _ => None,
        };
        // The Lookout: Sessions feeds it rows, triage and the user's messages
        // to the Lookout session (through the hooks and the view sets below).
        let lookout = host.data_dir.as_ref().map(|directory| {
            fleet::lookout::Lookout::open(
                Some(directory.clone()),
                Some(handle.clone()),
                config.clone(),
                provider_utilities.clone(),
                Some(session_snapshots.clone()),
            )
        });
        if let (Some(lookout), Some(tokens)) = (&lookout, &host.scoped_tokens) {
            lookout.attach_token_store(tokens.clone());
        }
        if let (Some(lookout), Some(reports), Some(delivery)) =
            (&lookout, &lookout_reports, &fleet_delivery)
        {
            lookout.attach_reports(reports.clone());
            reports.attach(
                Arc::downgrade(lookout),
                owner_lookup.clone(),
                delivery.messages(),
            );
        }
        // Its own folder, `<home>/.workspacer/lookout`, beside the hub's
        // worktrees.
        if let (Some(lookout), Some(home)) = (&lookout, &host.home_dir) {
            lookout.attach_home(home.clone());
        }
        let fleet_hooks = Arc::new(fleet::hooks::SessionHooks {
            tasks,
            wakes: wakes.clone(),
            lineage: lineage.clone(),
            artifacts: workflow_artifacts.clone(),
            lookout: lookout.clone(),
            delivery: fleet_delivery.clone(),
        });

        let wanted = sessions::wanted::Wanted::default();
        // Launch: the spawn coordinator, and the execution remote dispatch
        // runs paired workers' launches with.
        let mut remote_execution = host.remote_dispatch_execution.take();
        let spawn_coordinator = match (
            &configured,
            &config,
            &host.home_dir,
            &lifecycle,
            &worktrees,
            &workflow_runtime,
        ) {
            (
                Some(directory),
                Some(config),
                Some(home),
                Some(lifecycle),
                Some(worktrees),
                Some(workflow),
            ) => {
                let coordinator = launch::agent_spawn::SpawnCoordinator::new(
                    directory.clone(),
                    home.clone(),
                    config.clone(),
                    lifecycle.clone(),
                    workflow.clone(),
                    worktrees.clone(),
                );
                coordinator.set_replacements(Arc::new(fleet::hooks::SpawnLineage(
                    lineage
                        .as_ref()
                        .map(|lineage| lineage.state.clone())
                        .expect("replacement state opens with the config directory"),
                )));
                coordinator.set_events(handle.clone());
                coordinator.set_chat_items(chat_items.clone());
                coordinator.set_holds(wanted.holds.clone());
                if let Some(wakes) = &wakes {
                    coordinator.set_returning(wakes.clone());
                }
                if let Some(preparation) = launch_preparation.clone() {
                    coordinator.set_launch_integrations(handle.clone(), preparation);
                }
                // Sessions the Lookout starts belong to the user: whichever
                // launcher names it as their parent, the launch drops it.
                if let Some(lookout) = &lookout {
                    // It asks forks of running ones (`lookout.askFork`).
                    if let Some(engine) = host.engine.clone() {
                        lookout.attach_engine(engine);
                    }
                    // The Lookout picks threads back up (`lookout.resume`)
                    // as ordinary launches.
                    lookout.attach_launcher(Arc::downgrade(&coordinator));
                    let lookout = Arc::downgrade(lookout);
                    coordinator.set_lookout_session(Arc::new(move || {
                        lookout.upgrade().and_then(|lookout| lookout.session_id())
                    }));
                }
                if remote_execution.is_none()
                    && let Some(engine) = host.engine.clone()
                {
                    remote_execution = Some(launch::remote_execution(
                        &coordinator,
                        config.clone(),
                        engine,
                    ));
                }
                Some(coordinator)
            }
            _ => None,
        };

        // Topology's receiver of linked hubs' workers, which Fleet's wakes and
        // progress notes go back through.
        let remote_receiver = match remote_execution.clone() {
            Some(execution) => {
                let directory = host.config_dir.clone().ok_or_else(|| {
                    anyhow::anyhow!("remote execution requires a config directory")
                })?;
                let receiver = topology::remote_dispatch::Receiver::open(
                    directory,
                    handle.clone(),
                    execution,
                )?;
                if let Some(wakes) = &wakes {
                    wakes.attach_returns(Arc::new(Arc::downgrade(&receiver)));
                    let wakes = Arc::downgrade(wakes);
                    receiver.attach_owed(Arc::new(move |session| {
                        wakes.upgrade().is_some_and(|wakes| wakes.owes(session))
                    }));
                }
                Some(receiver)
            }
            None => None,
        };

        // Sessions: the shared open/seen/archive sets, terminals, the roster
        // inputs and live conversation streams.
        let view_sets = host
            .data_dir
            .as_ref()
            .map(|directory| sessions::ViewSets::open(directory, &handle));
        if let (Some(pull_requests), Some(coordinator)) = (&pull_requests, &spawn_coordinator) {
            coordinator.set_reviews(pull_requests.clone());
        }
        // Which of the attached tickets report what changes on them.
        if let (Some(sets), Some(tickets)) = (&view_sets, &tickets) {
            let tickets = tickets.clone();
            sets.references
                .follow(Box::new(move |attached| tickets.follows(attached)));
        }
        // A launch attaches the tickets and links it starts with.
        if let (Some(sets), Some(coordinator)) = (&view_sets, &spawn_coordinator) {
            coordinator.set_references(sets.references.clone());
        }
        if let (Some(sets), Some(lookout)) = (&view_sets, &lookout) {
            sets.open.set_lookout(lookout.clone());
            sets.triage.set_lookout(lookout.clone());
            lookout.attach_triage(sets.triage.clone());
        }
        let terminals = host.engine.clone().map(|engine| {
            sessions::terminals::Terminals::new(
                engine,
                handle.clone(),
                sessions::terminals::home(&host),
            )
        });
        if let (Some(terminals), Some(directory), Some(config)) =
            (&terminals, configured.as_ref(), config.as_ref())
        {
            terminals.enable_sign_in(directory.clone(), config.clone());
        }
        let roster = sessions::roster::Sources {
            layout: layout.clone(),
            upstream_layout: upstream_layout.clone(),
            open: view_sets.as_ref().map(|sets| sets.open.clone()),
            terminals: terminals.clone(),
        };
        // The Lookout's fleet picture reads what the sidebar lists.
        if let Some(lookout) = &lookout {
            lookout.attach_fleet_view(fleet::lookout::picture::FleetView {
                archive: view_sets.as_ref().map(|sets| sets.archive.clone()),
                roster: Some(roster.clone()),
                enrichers: Some(enrichers.clone()),
            });
        }
        let live_streams = host.engine.clone().map(|engine| {
            sessions::live_streams::LiveStreams::new(
                engine,
                session_snapshots.clone(),
                roster.clone(),
            )
        });

        // Browser: the sessions' rows say whose browsers may stay open.
        let browsers = browser::open(
            &host,
            handle.clone(),
            &endpoints,
            session_snapshots.clone(),
            config.clone(),
            site_asks.clone(),
        );

        // Boards: pages agents make, on a port of their own.
        let boards = boards::open(&host, owner_lookup.clone(), chat_items.clone());

        // Scheduling: the work queue, then jobs, which submit through it.
        let work_queue = scheduling::work_queue::open(
            &host,
            handle.clone(),
            config.clone(),
            remote_execution.clone(),
        )?;
        let jobs = scheduling::Jobs::open(&host, handle.clone(), work_queue.clone());
        if let (Some(jobs), Some(config)) = (&jobs, &config) {
            jobs.service.attach_config(config.clone());
        }
        if let Some(jobs) = &jobs {
            jobs.service
                .attach_providers(pull_requests.clone(), tickets.clone());
        }

        let outside = match (&configured, &host.home_dir) {
            (Some(directory), Some(home)) => Some(Arc::new(sessions::outside::Outside::new(
                directory.clone(),
                home.clone(),
                host.engine.clone(),
                lifecycle.clone(),
            ))),
            _ => None,
        };

        Ok(Self {
            host: Arc::new(host),
            handle,
            endpoints,
            session_snapshots,
            remote_proxy_snapshots,
            enrichers,
            site_asks,
            move_marks,
            upstream_layout,
            config,
            layout,
            provider_utilities,
            replacements: lineage.as_ref().map(|lineage| lineage.state.clone()),
            fleet_delivery,
            workflow_runtime,
            wakes,
            lookout,
            lookout_reports,
            workflow_artifacts,
            fleet_hooks,
            lifecycle,
            spawn_coordinator,
            remote_execution,
            remote_receiver,
            pull_requests,
            worktrees,
            tickets,
            ticket_proposals,
            memory,
            outside,
            confirmed_controls,
            view_sets,
            terminals,
            roster,
            live_streams,
            forgetters: Default::default(),
            linked_forgetters: Default::default(),
            wanted,
            linked_machines: Default::default(),
            chat_items,
            browsers,
            boards,
            work_queue,
            jobs,
        })
    }

    /// The config directory of a hub that serves its own configuration.
    pub(crate) fn configured_dir(&self) -> Option<PathBuf> {
        configured_dir(&self.host)
    }

    /// A session row from the hub projection with every context's host
    /// metadata: who owns a dispatch record, whom a wake reaches.
    pub(crate) fn local_lookup(&self) -> sessions::snapshots::RowLookup {
        sessions::snapshots::local_lookup(self.session_snapshots.clone(), self.enrichers.clone())
    }

    /// The shared open set, with a data directory.
    pub(crate) fn session_open(&self) -> Option<Arc<sessions::session_open::SessionOpen>> {
        self.view_sets.as_ref().map(|sets| sets.open.clone())
    }
    pub(crate) fn session_references(
        &self,
    ) -> Option<Arc<sessions::session_references::SessionReferences>> {
        self.view_sets.as_ref().map(|sets| sets.references.clone())
    }
}

/// The observers and tasks the installed contexts started. The runtime owns
/// them from here: it selects on the tasks and shuts each down.
pub(crate) struct Running {
    pub file_watches: Option<Arc<workspace::filewatch::Watches>>,
    pub filewatch_task: Option<Task>,
    pub library_watcher: Option<Arc<workspace::library_watch::Watcher>>,
    pub analytics_watcher: Option<Arc<usage::analytics::Watcher>>,
    pub thresholds: Option<Arc<fleet::thresholds::Thresholds>>,
    pub threshold_task: Option<Task>,
    pub session_task: Option<Task>,
    pub work_queue_task: Option<Task>,
    pub jobs_task: Option<Task>,
    pub topology: topology::Running,
}

/// Installs every context on `registrar`, against the services built before.
/// Registration is order-free except for the few `fallback_handler` defaults,
/// which each context registers after anything that could own the method
/// first; the order below also starts each context's work in data-flow
/// order (workflow artifacts start after the session service's first seed).
pub(crate) async fn install(
    registrar: &mut Registrar,
    services: &Services,
) -> anyhow::Result<Running> {
    shell::install(registrar, services);
    browser::install(registrar, services);
    boards::install(registrar, services).await;
    accounts::install(registrar, services);
    let analytics_watcher = usage::install(registrar, services)?;
    let (file_watches, filewatch_task, library_watcher) = workspace::install(registrar, services);
    let (thresholds, threshold_task) = fleet::install(registrar, services);
    launch::install(registrar, services);
    let session_task = sessions::install(registrar, services).await?;
    if let Some(service) = &services.workflow_artifacts {
        service.start();
    }
    let (work_queue_task, jobs_task) = scheduling::install(registrar, services);
    let topology = topology::install(registrar, services).await?;
    Ok(Running {
        file_watches,
        filewatch_task,
        library_watcher,
        analytics_watcher,
        thresholds,
        threshold_task,
        session_task,
        work_queue_task,
        jobs_task,
        topology,
    })
}
