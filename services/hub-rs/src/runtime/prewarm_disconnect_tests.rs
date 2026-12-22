//! A client's pre-warms go with its bus connection: `Core::disconnect`
//! records the close and discards what that connection (and only it) holds.
use super::*;
use crate::services::launch::agent_lifecycle::{
    LaunchEngine, LaunchPreparation, Lifecycle, Operation, PREWARM_TTL,
};
use crate::services::launch::spawn_plan;

#[derive(Default)]
struct Engine {
    discarded: Mutex<Vec<String>>,
}
impl LaunchPreparation for Engine {
    fn prepare<'a>(&'a self, _: &'a mut spawn_plan::Plan, _: &'a str) -> Operation<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn revoke<'a>(&'a self, _: &'a str, _: &'a str) -> Operation<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}
impl LaunchEngine for Engine {
    fn sessions(&self) -> Operation<'_, Value> {
        Box::pin(async { Ok(json!([])) })
    }
    fn spawn<'a>(&'a self, _: &'a spawn_plan::Plan) -> Operation<'a, Value> {
        Box::pin(async { bail!("not in this test") })
    }
    fn stop<'a>(&'a self, _: &'a str) -> Operation<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn prewarm<'a>(&'a self, _: &'a spawn_plan::Plan) -> Operation<'a, Value> {
        Box::pin(async { Ok(json!({"prewarmed": true})) })
    }
    fn discard_prewarm<'a>(&'a self, session: &'a str, _: &'a str) -> Operation<'a, ()> {
        Box::pin(async move {
            self.discarded.lock().unwrap().push(session.to_owned());
            Ok(())
        })
    }
}

fn resume(id: &str, home: &std::path::Path) -> spawn_plan::Plan {
    let params = json!({"cwd":home,"provider":"claude","transport":"stream","resumeSessionId":id});
    spawn_plan::resolve(&params, &json!({}), None, home, id, false).unwrap()
}

/// Connect a peer the way `serve` does: the next id of the broker's own.
fn connect(core: &mut Core) -> (u64, watch::Receiver<bool>) {
    let (reliable, _) = mpsc::channel(4);
    let (events, _) = mpsc::channel(4);
    let (closed, closing) = watch::channel(false);
    core.seq += 1;
    let id = core.seq;
    core.peers.insert(
        id,
        Peer {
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
        },
    );
    (id, closing)
}

#[tokio::test]
async fn a_closed_connection_takes_its_prewarms_and_only_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Arc::new(Engine::default());
    let lifecycle = Lifecycle::open(
        dir.path().join("launch.json"),
        engine.clone(),
        engine.clone(),
    )
    .unwrap();
    let mut core = Core::fixture(Options::default());
    core.services.lifecycle = Some(lifecycle.clone());
    let (first, closing) = connect(&mut core);
    let (second, _) = connect(&mut core);
    let (idle, _) = connect(&mut core);
    // Each pre-warm is owned by its caller's connection id.
    for (owner, session) in [(first, "a"), (second, "b")] {
        let answer = lifecycle
            .prewarm_by(owner, resume(session, dir.path()), PREWARM_TTL)
            .await
            .unwrap();
        assert_eq!(answer, json!({"prewarmed": true}));
    }
    // A connection holding none closes: nothing is discarded.
    core.disconnect(idle);
    tokio::task::yield_now().await;
    assert_eq!(lifecycle.prewarmed_sessions(), ["a", "b"]);

    core.disconnect(first);
    assert!(*closing.borrow(), "the connection was closed");
    for _ in 0..2000 {
        if lifecycle.prewarmed_sessions() == ["b"] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert_eq!(
        lifecycle.prewarmed_sessions(),
        ["b"],
        "only the closed one's"
    );
    assert_eq!(*engine.discarded.lock().unwrap(), ["a"]);
    assert!(!lifecycle.holds_prewarm(first));
    // Its close is remembered: a pre-warm still on its way for it lands
    // discarded, and the session's next cancel from a reconnect can reach
    // nothing of a live client's.
    let late = lifecycle
        .prewarm_by(first, resume("c", dir.path()), PREWARM_TTL)
        .await
        .unwrap();
    assert_eq!(late, json!({"prewarmed": false, "reason": "closed"}));
    assert!(!lifecycle.discard_prewarm_by(first + 100, Some("b")).await);
    assert_eq!(lifecycle.prewarmed_sessions(), ["b"]);
}
