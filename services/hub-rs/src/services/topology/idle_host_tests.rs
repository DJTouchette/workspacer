use super::*;
use crate::services::topology::quiescence::{ClientInfo, Evidence};

fn settings() -> Settings {
    Settings::default()
}

fn fixed(settings: Settings) -> SettingsSource {
    Arc::new(move || settings.clone())
}

fn evidence(sessions: Value, clients: Vec<ClientInfo>) -> Evidence {
    Evidence {
        now_ms: 1_000_000,
        sessions: Ok(sessions),
        clients: Ok(clients),
        jobs: Ok(vec![]),
        peers: Ok(vec![]),
        operations: vec![],
    }
}

fn client() -> ClientInfo {
    ClientInfo {
        connection_id: 7,
        label: "phone".into(),
        activity_seq: 1,
        // Quiet for hours: an attached client still blocks.
        idle_active_ms: 0,
        provider: false,
        plugin: false,
        internal: false,
    }
}

#[test]
fn classification_follows_the_four_states() {
    let idle = evidence(json!([{"sessionId":"a","mode":"input"}]), vec![]);
    assert_eq!(classify(&idle).0, Phase::Idle);
    let busy = evidence(json!([{"sessionId":"a","mode":"responding"}]), vec![]);
    assert_eq!(classify(&busy).0, Phase::Active);
    let waiting = evidence(json!([{"sessionId":"a","mode":"approval"}]), vec![]);
    assert_eq!(classify(&waiting).0, Phase::WaitingOnUser);
    let attached = evidence(json!([]), vec![client()]);
    assert_eq!(
        classify(&attached).0,
        Phase::Active,
        "an open client blocks"
    );
    let mut internal = client();
    internal.internal = true;
    assert_eq!(
        classify(&evidence(json!([]), vec![internal])).0,
        Phase::Idle
    );
    // Nothing would wake the host for a job, so one with a next run keeps it
    // up, a shell job and a distant one too. One that runs only when asked
    // does not.
    for (next_run_ms, phase) in [
        (Some(1_000_000 + 7 * 24 * 3_600_000), Phase::Active),
        (None, Phase::Idle),
    ] {
        let mut scheduled = evidence(json!([]), vec![]);
        scheduled.jobs = Ok(vec![crate::services::topology::quiescence::JobInfo {
            id: "weekly".into(),
            name: "weekly".into(),
            action_kind: "shell".into(),
            next_run_ms,
            running: false,
        }]);
        assert_eq!(classify(&scheduled).0, phase);
    }
    let ended = evidence(json!([{"sessionId":"a","mode":"stopped"}]), vec![]);
    assert_eq!(classify(&ended).0, Phase::Idle, "paused sessions are quiet");
    let unreadable = Evidence::unknown(0);
    assert_eq!(
        classify(&unreadable).0,
        Phase::Active,
        "unknown is never idle"
    );
}

#[tokio::test(start_paused = true)]
async fn idle_quiesces_after_the_grace_and_an_inbound_request_wakes() {
    let mut machine = Machine::new(&settings());
    let t0 = Instant::now();
    assert_eq!(machine.step(Phase::Idle, t0), Action::None);
    assert_eq!(
        machine.step(Phase::Idle, t0 + Duration::from_secs(119)),
        Action::None
    );
    assert_eq!(
        machine.step(Phase::Idle, t0 + Duration::from_secs(120)),
        Action::Quiesce
    );
    machine.quiesced(t0 + Duration::from_secs(120));
    assert_eq!(
        machine.step(Phase::Idle, t0 + Duration::from_secs(200)),
        Action::None,
        "quiesced emits nothing"
    );
    assert!(machine.wake());
    assert_eq!(machine.phase, Phase::Active);
    assert!(!machine.wake(), "a second request is not a wake");
    // The grace starts over.
    let t1 = t0 + Duration::from_secs(300);
    assert_eq!(machine.step(Phase::Idle, t1), Action::None);
    assert_eq!(
        machine.step(Phase::Idle, t1 + Duration::from_secs(60)),
        Action::None
    );
}

#[tokio::test(start_paused = true)]
async fn activity_resets_the_grace() {
    let mut machine = Machine::new(&settings());
    let t0 = Instant::now();
    machine.step(Phase::Idle, t0);
    machine.step(Phase::Active, t0 + Duration::from_secs(100));
    assert_eq!(
        machine.step(Phase::Idle, t0 + Duration::from_secs(130)),
        Action::None
    );
    assert_eq!(
        machine.step(Phase::Idle, t0 + Duration::from_secs(250)),
        Action::Quiesce
    );
}

#[tokio::test(start_paused = true)]
async fn waiting_heartbeats_only_when_asked_to_stay_awake() {
    let t0 = Instant::now();
    let mut awake = Machine::new(&Settings {
        keep_awake_while_waiting: true,
        ..settings()
    });
    assert_eq!(awake.step(Phase::WaitingOnUser, t0), Action::Heartbeat);
    assert_eq!(
        awake.step(Phase::WaitingOnUser, t0 + Duration::from_secs(60)),
        Action::None
    );
    assert_eq!(
        awake.step(Phase::WaitingOnUser, t0 + Duration::from_secs(210)),
        Action::Heartbeat
    );
    for minute in 4..30 {
        let action = awake.step(Phase::WaitingOnUser, t0 + Duration::from_secs(minute * 60));
        assert_ne!(action, Action::Quiesce, "never sleeps while waiting");
    }

    let mut sleepy = Machine::new(&settings());
    assert_eq!(sleepy.step(Phase::WaitingOnUser, t0), Action::None);
    assert_eq!(
        sleepy.step(Phase::WaitingOnUser, t0 + Duration::from_secs(120)),
        Action::Quiesce
    );
}

#[tokio::test(start_paused = true)]
async fn watchdog_fires_when_quiesced_too_long_and_work_wakes_without_a_request() {
    let mut machine = Machine::new(&settings());
    let t0 = Instant::now();
    machine.quiesced(t0);
    assert_eq!(
        machine.step(Phase::Idle, t0 + Duration::from_secs(899)),
        Action::None
    );
    assert_eq!(
        machine.step(Phase::Idle, t0 + Duration::from_secs(900)),
        Action::Watchdog
    );
    assert_eq!(
        machine.step(Phase::Idle, t0 + Duration::from_secs(901)),
        Action::None,
        "once per window"
    );
    assert_eq!(
        machine.step(Phase::Active, t0 + Duration::from_secs(950)),
        Action::Wake
    );
    assert_eq!(machine.phase, Phase::Active);
}

fn env(pairs: Vec<(&'static str, &'static str)>) -> impl Fn(&str) -> String {
    move |key: &str| {
        pairs
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string())
            .unwrap_or_default()
    }
}

#[test]
fn settings_come_from_config_with_environment_overrides() {
    let none = env(vec![]);
    assert_eq!(Settings::resolve(&Value::Null, &none), Settings::default());
    let config = json!({"server": {
        "keepAwakeWhileWaiting": true,
        "idleGraceSeconds": 300,
        "sessionIdleMinutes": 0,
        "heartbeatUrl": "https://example.test/ping"
    }});
    let s = Settings::resolve(&config, &none);
    assert!(s.keep_awake_while_waiting);
    assert_eq!(s.idle_grace, Duration::from_secs(300));
    assert_eq!(s.session_idle_shutdown, None, "0 turns the session cap off");
    assert_eq!(s.heartbeat_url, "https://example.test/ping");
    assert!(s.warnings.is_empty());

    let over = env(vec![
        ("WKS_KEEP_AWAKE_WHILE_WAITING", "false"),
        ("WKS_SESSION_IDLE_MINUTES", "3"),
    ]);
    let s = Settings::resolve(&config, &over);
    assert!(!s.keep_awake_while_waiting, "the environment wins");
    assert_eq!(s.session_idle_shutdown, Some(Duration::from_secs(180)));
    assert_eq!(s.idle_grace, Duration::from_secs(300));
}

#[test]
fn a_bad_setting_keeps_its_default_and_says_so() {
    let config = json!({"server": {
        "idleGraceSeconds": 1,
        "keepAwakeWhileWaiting": "maybe",
        "heartbeatUrl": "http://example.test/",
        "sessionIdleMinutes": "soon"
    }});
    let s = Settings::resolve(&config, &env(vec![]));
    let d = Settings::default();
    assert_eq!(s.idle_grace, d.idle_grace);
    assert_eq!(s.keep_awake_while_waiting, d.keep_awake_while_waiting);
    assert_eq!(s.heartbeat_url, d.heartbeat_url);
    assert_eq!(s.session_idle_shutdown, Some(Duration::from_secs(300)));
    assert_eq!(s.warnings.len(), 4, "{:?}", s.warnings);
}

#[tokio::test(start_paused = true)]
async fn a_live_settings_change_applies_at_the_next_step() {
    let mut machine = Machine::new(&settings());
    let t0 = Instant::now();
    machine.step(Phase::Idle, t0);
    machine.apply(&Settings {
        idle_grace: Duration::from_secs(600),
        ..settings()
    });
    assert_eq!(
        machine.step(Phase::Idle, t0 + Duration::from_secs(300)),
        Action::None
    );
    assert_eq!(
        machine.step(Phase::Idle, t0 + Duration::from_secs(600)),
        Action::Quiesce
    );
}

#[test]
fn agent_processes_are_recognised_by_name_or_package_path() {
    let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert!(is_agent("claude", &argv(&["claude", "--resume", "x"])));
    assert!(is_agent(
        "node",
        &argv(&[
            "node",
            "/usr/local/lib/node_modules/@anthropic-ai/claude-code/cli.js"
        ])
    ));
    assert!(is_agent("MainThread", &argv(&["/usr/local/bin/claude"])));
    assert!(!is_agent("node", &argv(&["node", "server.js"])));
    assert!(!is_agent(
        "workspacer-rust",
        &argv(&["workspacer-rust", "serve"])
    ));
}

#[test]
fn a_quiesce_removes_only_agents_the_hub_started_unless_the_machine_is_its_own() {
    let row = |pid, parent, agent| Running { pid, agent, parent };
    let running = [
        row(10, 1, false),  // this hub
        row(11, 10, true),  // its agent
        row(12, 11, false), // a shell that agent runs
        row(13, 12, true),  // and an agent under it
        row(20, 1, false),  // the user's terminal
        row(21, 20, true),  // and what they run in it
        row(22, 1, true),   // one they left running
        row(30, 31, true),  // a table caught mid-change
        row(31, 30, false),
    ];
    assert_eq!(reapable(&running, 10, false), [11, 13]);
    assert_eq!(reapable(&running, 10, true), [11, 13, 21, 22, 30]);
    // A hub started from inside an agent's session never removes that agent.
    assert_eq!(reapable(&running, 12, false), [13]);
}

#[test]
fn proc_net_tables_parse_and_classify_direction() {
    let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 00000000:1ED7 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 111 1 0 100 0 0 10 0\n\
   1: 0100007F:1ED3 0100007F:9C40 01 00000000:00000000 00:00000000 00000000  1000        0 112 1 0 20 4 30 10 -1\n\
   2: 0B00000A:1ED7 0200000A:D431 01 00000000:00000000 00:00000000 00000000  1000        0 113 1 0 20 4 30 10 -1\n\
   3: 0B00000A:B2C4 08080808:01BB 01 00000000:00000000 00:00000000 00000000  1000        0 114 1 0 20 4 30 10 -1\n\
   4: 0B00000A:B2C5 08080808:01BB 06 00000000:00000000 00:00000000 00000000  1000        0 0 1 0 20 4 30 10 -1\n";
    let sockets = sockets::classify(sockets::parse_table("tcp", tcp));
    let get = |inode: u64| sockets.iter().find(|s| s.inode == inode).unwrap();
    assert_eq!(get(112).direction, "local");
    assert_eq!(get(113).direction, "inbound", "accepted on our port 7895");
    let out = get(114);
    assert_eq!(out.direction, "outbound");
    assert_eq!(out.remote, "8.8.8.8:443");
    assert_eq!(out.local, "10.0.0.11:45764");
    assert!(
        !sockets
            .iter()
            .any(|s| s.inode == 111 || s.state == "TIME_WAIT"),
        "listeners and TIME_WAIT are not traffic"
    );
    let v6 = "  sl  local_address                         remote_address                        st\n\
   0: 0000000000000000FFFF00000B00000A:B2C4 0000000000000000FFFF000008080808:01BB 01 00000000:00000000 00:00000000 00000000  1000        0 115 1\n";
    let parsed = sockets::parse_table("tcp6", v6);
    assert_eq!(parsed[0].remote, "8.8.8.8:443", "v4-mapped prints as v4");
}

struct FakeEffects {
    log: Mutex<Vec<String>>,
    held: Mutex<Vec<String>>,
    /// A request that lands while the pause runs.
    arrive_during_pause: Mutex<Option<std::sync::Weak<IdleHost>>>,
}
impl FakeEffects {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            log: Mutex::new(vec![]),
            held: Mutex::new(vec![]),
            arrive_during_pause: Mutex::new(None),
        })
    }
}
impl Effects for FakeEffects {
    fn pause_sessions(&self, include_waiting: bool) -> Result<Vec<String>> {
        self.log
            .lock()
            .unwrap()
            .push(format!("pause:{include_waiting}"));
        if let Some(host) = self
            .arrive_during_pause
            .lock()
            .unwrap()
            .take()
            .and_then(|weak| weak.upgrade())
        {
            host.inbound();
        }
        Ok(vec!["s1".into()])
    }
    fn reap_agents(&self, _grace: Duration) -> BoxFuture<'_, Reaped> {
        self.log.lock().unwrap().push("reap".into());
        Box::pin(async {
            Reaped {
                terminated: vec![42],
                killed: vec![],
            }
        })
    }
    fn held_sessions(&self) -> Result<Vec<String>> {
        self.log.lock().unwrap().push("held".into());
        Ok(self.held.lock().unwrap().clone())
    }
    fn heartbeat(&self, _url: String) -> BoxFuture<'_, Result<()>> {
        self.log.lock().unwrap().push("heartbeat".into());
        Box::pin(async { Ok(()) })
    }
    fn sockets(&self) -> Value {
        json!({"outboundCount":0,"outbound":[],"inbound":[]})
    }
}
struct FixedSource(Value);
impl EvidenceSource for FixedSource {
    fn read(&self) -> BoxFuture<'_, Result<Evidence>> {
        let sessions = self.0.clone();
        Box::pin(async move { Ok(evidence(sessions, vec![])) })
    }
}

#[tokio::test(start_paused = true)]
async fn quiesce_pauses_reaps_records_and_restores() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("idle-host.json");
    let effects = FakeEffects::new();
    let host = IdleHost::new(
        Config {
            state_file: Some(state.clone()),
            ..Config::default()
        },
        fixed(settings()),
        Arc::new(FixedSource(json!([{"sessionId":"s1","mode":"input"}]))),
        effects.clone(),
    );
    assert_eq!(host.tick().await, Action::None);
    tokio::time::advance(Duration::from_secs(121)).await;
    assert_eq!(host.tick().await, Action::Quiesce);
    assert_eq!(host.phase(), Phase::Quiesced);
    assert_eq!(
        *effects.log.lock().unwrap(),
        ["pause:true", "held", "reap"],
        "waiting sessions go too when not kept awake"
    );
    let status = host.status();
    assert_eq!(status["phase"], "QUIESCED");
    assert_eq!(status["lastQuiesce"]["pausedSessions"], json!(["s1"]));
    assert_eq!(status["sockets"]["outboundCount"], 0);

    host.inbound();
    assert_eq!(host.phase(), Phase::Active);
    assert!(host.status()["lastWakeAt"].is_string());

    // A cold start reads what the last quiesce left on the volume.
    let again = IdleHost::new(
        Config {
            state_file: Some(state),
            ..Config::default()
        },
        fixed(settings()),
        Arc::new(FixedSource(json!([]))),
        effects,
    );
    assert_eq!(
        again.status()["restoredFrom"]["pausedSessions"],
        json!(["s1"])
    );
}

fn idle_host_with(effects: Arc<FakeEffects>) -> Arc<IdleHost> {
    IdleHost::new(
        Config::default(),
        fixed(settings()),
        Arc::new(FixedSource(json!([{"sessionId":"s1","mode":"input"}]))),
        effects,
    )
}

#[tokio::test(start_paused = true)]
async fn a_session_the_pause_cannot_stop_keeps_the_host_awake_and_unreaped() {
    let effects = FakeEffects::new();
    *effects.held.lock().unwrap() = vec!["tui".into()];
    let host = idle_host_with(effects.clone());
    host.tick().await;
    tokio::time::advance(Duration::from_secs(121)).await;
    assert_eq!(host.tick().await, Action::Quiesce);
    assert_ne!(host.phase(), Phase::Quiesced);
    assert_eq!(
        *effects.log.lock().unwrap(),
        ["pause:true", "held"],
        "nothing reaped"
    );
    assert!(
        host.status()["lastPostponed"]["reason"]
            .as_str()
            .unwrap()
            .contains("tui")
    );
    // It waits out another grace period before it tries again.
    tokio::time::advance(Duration::from_secs(60)).await;
    assert_eq!(host.tick().await, Action::None);
    effects.held.lock().unwrap().clear();
    tokio::time::advance(Duration::from_secs(61)).await;
    assert_eq!(host.tick().await, Action::Quiesce);
    assert_eq!(host.phase(), Phase::Quiesced);
}

#[tokio::test(start_paused = true)]
async fn a_request_during_the_quiesce_cancels_it() {
    let effects = FakeEffects::new();
    let host = idle_host_with(effects.clone());
    *effects.arrive_during_pause.lock().unwrap() = Some(Arc::downgrade(&host));
    host.tick().await;
    tokio::time::advance(Duration::from_secs(121)).await;
    assert_eq!(host.tick().await, Action::Quiesce);
    assert_ne!(host.phase(), Phase::Quiesced);
    assert_eq!(
        *effects.log.lock().unwrap(),
        ["pause:true"],
        "nothing reaped"
    );
}
