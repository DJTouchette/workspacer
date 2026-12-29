use super::*;
fn fixture() -> (Core, Caller) {
    let (reliable, _) = mpsc::channel(4);
    let (events, _) = mpsc::channel(4);
    let (closed, _) = watch::channel(false);
    let peer = Peer {
        facade_access: None,
        delegated: None,
        ticket_decider: None,
        wants_caller_context: false,
        close_code: Arc::new(AtomicU16::new(0)),
        network: Arc::new(AtomicBool::new(false)),
        close_done: watch::channel(false).1,
        local_facade: false,
        internal: false,
        activity_seq: 1,
        last_active_ms: 0,
        last_interaction_ms: 0,
        reports_interaction: false,
        identity: Identity::host("fixture"),
        credential: None,
        reliable,
        events,
        closed,
        topics: Vec::new(),
        demand: Vec::new(),
        held_demand: BTreeSet::new(),
        desynced: Arc::new(Mutex::new(BTreeSet::new())),
    };
    let pending = Pending {
        caller: 1,
        provider: None,
        correlation: "caller-request".into(),
        method: "launch.spawn".into(),
        deadline: Instant::now() + Duration::from_secs(10),
        selected_integration: Some("fixture".into()),
        launch_permit: None,
        launch_prepared: false,
        work: None,
    };
    let mut core = Core::fixture(Options::default());
    core.peers = HashMap::from([(1, peer)]);
    core.pending = HashMap::from([(7, pending)]);
    core.seq = 7;
    let core = core;
    let caller = Caller {
        call_id: 7,
        activity_seq: 0,
        federated: false,
        connection_id: 1,
        authenticated_host: true,
        trusted: true,
        scope: "operator".into(),
        plugin_id: String::new(),
        token_id: String::new(),
        relay_scope: None,
        shows_browsers: false,
        decider: None,
        hub_service: false,
    };
    (core, caller)
}
#[test]
fn proof_binds_selected_plugin_session_nonce_and_one_pending_call() {
    let (mut core, caller) = fixture();
    assert!(
        core.begin_launch(&caller, "session".into(), "unselected".into())
            .is_err()
    );
    let permit = core
        .begin_launch(&caller, "session".into(), "fixture".into())
        .unwrap();
    assert!(core.check_launch(&permit, false).is_ok());
    let mut forged = permit.clone();
    forged.session_id = "another-session".into();
    assert!(core.check_launch(&forged, false).is_err());
    let mut forged = permit.clone();
    forged.nonce = "forged".into();
    assert!(core.check_launch(&forged, false).is_err());
    assert!(
        core.begin_launch(&caller, "session".into(), "fixture".into())
            .is_err()
    );
    core.check_launch(&permit, true).unwrap();
    assert!(core.check_launch(&permit, false).is_err());
    assert!(
        core.begin_launch(&caller, "another-session".into(), "fixture".into())
            .is_err()
    );
}
#[test]
fn proof_cannot_outlive_connection_deadline_or_owner_authority() {
    let (mut closed, caller) = fixture();
    closed.peers[&caller.connection_id]
        .closed
        .send_replace(true);
    assert!(
        closed
            .begin_launch(&caller, "session".into(), "fixture".into())
            .is_err()
    );
    let (mut core, caller) = fixture();
    let permit = core
        .begin_launch(&caller, "session".into(), "fixture".into())
        .unwrap();
    core.peers[&1].closed.send_replace(true);
    assert!(core.check_launch(&permit, false).is_err());
    core.peers[&1].closed.send_replace(false);
    core.peers.get_mut(&1).unwrap().identity.federated = true;
    assert!(core.check_launch(&permit, false).is_err());
    core.peers.get_mut(&1).unwrap().identity.federated = false;
    core.pending.get_mut(&7).unwrap().deadline = Instant::now() - Duration::from_secs(1);
    assert!(core.check_launch(&permit, false).is_err());
    core.pending.get_mut(&7).unwrap().deadline = Instant::now() + Duration::from_secs(10);
    core.peers.remove(&1);
    assert!(core.check_launch(&permit, false).is_err());
    let (mut core, caller) = fixture();
    core.peers.get_mut(&1).unwrap().identity.kind = Kind::Scoped(crate::auth::Record {
        scope: "operator".into(),
        ..Default::default()
    });
    assert!(
        core.begin_launch(&caller, "session".into(), "fixture".into())
            .is_err()
    );
    let (mut core, caller) = fixture();
    core.pending.get_mut(&7).unwrap().method = "hub:peer/launch.spawn".into();
    assert!(
        core.begin_launch(&caller, "session".into(), "fixture".into())
            .is_err()
    );
}
#[test]
fn cancellation_uses_original_caller_correlation_and_revokes_launch_proof() {
    let (mut core, caller) = fixture();
    let permit = core
        .begin_launch(&caller, "session".into(), "fixture".into())
        .unwrap();
    core.pending.insert(
        8,
        Pending {
            caller: 1,
            provider: None,
            correlation: "sibling".into(),
            method: "config.get".into(),
            deadline: Instant::now() + Duration::from_secs(30),
            selected_integration: None,
            launch_permit: None,
            launch_prepared: false,
            work: None,
        },
    );
    core.cancel_call(2, "caller-request");
    core.cancel_call(1, "7");
    assert!(core.check_launch(&permit, false).is_ok());
    core.cancel_call(1, "caller-request");
    assert!(core.check_launch(&permit, false).is_err());
    assert!(!core.pending.contains_key(&7));
    assert!(core.pending.contains_key(&8));
}
