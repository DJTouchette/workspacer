use super::terminals::terminal_task_id;
use super::*;
use crate::session::background_tasks as bg;
use crate::session::codex_controls::CodexControlHandle;
use crate::session::conversation::ConversationItem;

type Fixture = (
    SessionStore,
    ConversationStore,
    Extras,
    mpsc::UnboundedReceiver<Value>,
    mpsc::UnboundedSender<Value>,
    PathBuf,
);

fn fixture(experimental: bool) -> Fixture {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed("s", "/work", "codex");
    let logs = std::env::temp_dir()
        .join("claudemon-codex-extras-tests")
        .join(uuid::Uuid::new_v4().to_string());
    let extras = Extras::new(
        "s",
        "/work",
        experimental,
        collaboration_seed(Some("gpt-5.5"), Some("high")),
    )
    .with_platform(false, logs.clone());
    let (tx, rx) = mpsc::unbounded_channel();
    (store, conv, extras, rx, tx, logs)
}

fn drain(rx: &mut mpsc::UnboundedReceiver<Value>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(v) = rx.try_recv() {
        out.push(v);
    }
    out
}

fn notices(conv: &ConversationStore) -> Vec<String> {
    conv.snapshot("s")
        .map(|(_, items)| items)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i {
            ConversationItem::AssistantNotice { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

#[test]
fn review_items_become_notices() {
    let entered = translate(
        "item/started",
        &json!({"item":{"type":"enteredReviewMode","id":"t9","review":"current changes"}}),
    );
    assert!(
        matches!(&entered[..], [AgentUpdate::Notice(t)] if t == "Codex review started: current changes")
    );
    // The started half of exitedReviewMode carries nothing to render.
    assert!(translate(
        "item/started",
        &json!({"item":{"type":"exitedReviewMode","id":"t9","review":"x"}})
    )
    .is_empty());
    let exited = translate(
        "item/completed",
        &json!({"item":{"type":"exitedReviewMode","id":"t9","review":"Looks solid.\n\n- Prefer X — app.rs:10"}}),
    );
    // What it found comes as a message of its own.
    assert!(matches!(&exited[..], [AgentUpdate::Notice(text)] if text == "Codex review finished"));
}

#[test]
fn a_completed_plan_item_is_rendered_and_deltas_are_not() {
    let done = translate(
        "item/completed",
        &json!({"item":{"type":"plan","id":"p","text":"1. Read\n2. Fix"}}),
    );
    assert!(
        matches!(&done[..], [AgentUpdate::Message(id), AgentUpdate::AssistantText(t)] if id == "p" && t.contains("**Proposed plan**") && t.ends_with("2. Fix"))
    );
    assert!(translate("item/plan/delta", &json!({"itemId":"p","delta":"1."})).is_empty());
    assert!(translate(
        "item/started",
        &json!({"item":{"type":"plan","id":"p","text":""}})
    )
    .is_empty());
    // codex::translate carries it too, and does not double it as a checklist.
    let via_driver = crate::providers::codex::translate(
        "item/completed",
        &json!({"item":{"type":"plan","id":"p","text":"do it"}}),
    );
    assert!(matches!(
        &via_driver[..],
        [AgentUpdate::Message(_), AgentUpdate::AssistantText(_)]
    ));
}

#[test]
fn plan_mode_stamps_collaboration_mode_only_once_chosen() {
    let c = collaboration_seed(Some("gpt-5.5"), Some("high"));
    let mut params = json!({"threadId":"t"});
    stamp_turn(&mut params, Some(&c));
    assert!(
        params.get("collaborationMode").is_none(),
        "unavailable: untouched"
    );
    c.available.store(true, Ordering::Relaxed);
    stamp_turn(&mut params, Some(&c));
    assert!(
        params.get("collaborationMode").is_none(),
        "never chosen: untouched"
    );
    *c.plan_effort.lock().unwrap() = Some(json!("medium"));
    c.set_plan(true);
    stamp_turn(&mut params, Some(&c));
    assert_eq!(
        params["collaborationMode"],
        json!({"mode":"plan","settings":{"model":"gpt-5.5","reasoning_effort":"medium","developer_instructions":null}})
    );
    // Leaving plan mode says so explicitly, with the thread's own effort.
    c.set_plan(false);
    let mut next = json!({});
    stamp_turn(&mut next, Some(&c));
    assert_eq!(next["collaborationMode"]["mode"], "default");
    assert_eq!(
        next["collaborationMode"]["settings"]["reasoning_effort"],
        "high"
    );
    // No model known: the turn goes without the mode rather than be refused.
    let blind = collaboration_seed(None, None);
    blind.available.store(true, Ordering::Relaxed);
    blind.set_plan(true);
    let mut p = json!({});
    stamp_turn(&mut p, Some(&blind));
    assert!(p.get("collaborationMode").is_none());
}

#[test]
fn initialize_capabilities_and_startup_follow_the_opt_in() {
    let (_s, _c, mut off, mut rx, tx, _) = fixture(false);
    assert_eq!(off.initialize_capabilities(), None);
    off.startup(&tx);
    assert!(
        drain(&mut rx).is_empty(),
        "no opt-in, not Windows: nothing sent"
    );
    let (_s, _c, on, mut rx, tx, logs) = fixture(true);
    let mut on = on.with_platform(true, logs);
    assert_eq!(
        on.initialize_capabilities(),
        Some(json!({"experimentalApi":true}))
    );
    on.startup(&tx);
    let sent: Vec<String> = drain(&mut rx)
        .iter()
        .map(|v| v["method"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(sent, ["windowsSandbox/readiness", "collaborationMode/list"]);
}

#[test]
fn collaboration_list_enables_plan_mode_and_permission_mode_switches_it() {
    let (store, conv, mut x, mut rx, tx, _) = fixture(true);
    let (ctl, _ctl_rx) = mpsc::unbounded_channel();
    let (prompts, _prompts_rx) = mpsc::unbounded_channel();
    store.register_managed_prompt("s", prompts);
    store.register_managed_yolo(
        "s",
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        false,
    );
    store.register_codex_control(
        "s",
        CodexControlHandle {
            tx: ctl,
            collaboration: x.collaboration.clone(),
        },
    );
    assert_eq!(
        store.set_managed_permission_mode("s", "plan"),
        Err(crate::session::PermissionSwitchError::PlanUnavailable)
    );
    x.startup(&tx);
    let list = drain(&mut rx).pop().unwrap();
    assert!(x.intercept(
        &json!({"id": list["id"], "result": {"data":[
            {"name":"Default","mode":"default","model":null,"reasoning_effort":null},
            {"name":"Plan","mode":"plan","model":null,"reasoning_effort":"medium"}]}}),
        &store,
        &conv,
        &tx,
        None
    ));
    assert_eq!(
        store.get("s").unwrap().collaboration_mode.as_deref(),
        Some("default")
    );
    // `plan` answers with the approval posture it kept.
    assert_eq!(store.set_managed_permission_mode("s", "plan"), Ok("ask"));
    assert!(x.collaboration.is_plan());
    assert_eq!(
        store.get("s").unwrap().collaboration_mode.as_deref(),
        Some("plan")
    );
    assert_eq!(store.set_managed_permission_mode("s", "ask"), Ok("ask"));
    assert!(!x.collaboration.is_plan());
    assert_eq!(
        store.get("s").unwrap().collaboration_mode.as_deref(),
        Some("default")
    );
}

#[test]
fn a_build_without_the_methods_degrades_every_probe_quietly() {
    let (store, conv, x, mut rx, tx, logs) = fixture(true);
    let mut x = x.with_platform(true, logs);
    x.startup(&tx);
    x.observe(
        &json!({"method":"turn/started","params":{}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    // Real Codex's refusal of a method it does not know: -32600 with
    // its whole method list.
    let list: Vec<String> = (0..400).map(|i| format!("`method/{i}`")).collect();
    let not_found = json!({"code":-32600,"message":format!(
        "Invalid request: unknown variant `thread/goal/get`, expected one of {}",
        list.join(", "))});
    let probes = drain(&mut rx);
    assert_eq!(probes.len(), 3, "readiness, collaboration list, goal get");
    for request in probes {
        assert!(x.intercept(
            &json!({"id": request["id"], "error": not_found}),
            &store,
            &conv,
            &tx,
            Some("t")
        ));
    }
    let row = store.get("s").unwrap();
    assert!(
        row.goal.is_none() && row.windows_sandbox.is_none() && row.collaboration_mode.is_none()
    );
    assert!(!x.collaboration.is_available());
    assert!(notices(&conv).is_empty(), "a missing feature is not news");
    // A user action on a missing method answers with the reason.
    let (reply, mut verdict) = oneshot::channel();
    x.control(
        CodexControl {
            op: CodexOp::ClearGoal,
            reply,
        },
        &tx,
        Some("t"),
    );
    let req = drain(&mut rx).pop().unwrap();
    assert_eq!(req["method"], "thread/goal/clear");
    x.intercept(
        &json!({"id": req["id"], "error": not_found}),
        &store,
        &conv,
        &tx,
        Some("t"),
    );
    assert_eq!(
        verdict.try_recv().unwrap(),
        Err("this Codex build does not support thread/goal/clear".to_string())
    );
    // Our responses are always consumed; anything else never is.
    assert!(!x.intercept(
        &json!({"id": 3, "result": {}}),
        &store,
        &conv,
        &tx,
        Some("t")
    ));
    assert!(!x.intercept(
        &json!({"id":"workspacer-skill-roots","result":{}}),
        &store,
        &conv,
        &tx,
        Some("t")
    ));
    // Without the opt-in an experimental method's refusal names it.
    assert_eq!(
        rpc_error(
            "collaborationMode/list",
            &json!({"code":-32600,"message":"collaborationMode/list requires experimentalApi capability"})
        ),
        "collaborationMode/list needs the codex.experimentalApi opt-in"
    );
}

#[test]
fn goals_load_on_subscribe_follow_notifications_and_set_or_clear() {
    let (store, conv, mut x, mut rx, tx, _) = fixture(false);
    x.observe(
        &json!({"method":"turn/started","params":{}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        false,
    );
    assert!(
        drain(&mut rx).is_empty(),
        "nothing before the thread is joined"
    );
    x.observe(
        &json!({"id":2,"result":{"model":"gpt-5.4","reasoningEffort":"low","thread":{"id":"t","name":"Fix login"}}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    let get = drain(&mut rx).pop().unwrap();
    assert_eq!(get["method"], "thread/goal/get");
    assert_eq!(get["params"], json!({"threadId":"t"}));
    assert_eq!(
        store.get("s").unwrap().thread_name.as_deref(),
        Some("Fix login")
    );
    assert_eq!(
        x.collaboration.model.lock().unwrap().as_deref(),
        Some("gpt-5.4")
    );
    x.intercept(
        &json!({"id":get["id"],"result":{"goal":{"threadId":"t","objective":"Ship v2","status":"active","tokenBudget":null,"tokensUsed":10,"timeUsedSeconds":3,"createdAt":1,"updatedAt":2}}}),
        &store,
        &conv,
        &tx,
        Some("t"),
    );
    let goal = store.get("s").unwrap().goal.unwrap();
    assert_eq!(
        (
            goal.objective.as_str(),
            goal.status.as_str(),
            goal.token_budget
        ),
        ("Ship v2", "active", None)
    );
    assert_eq!(
        serde_json::to_value(&goal).unwrap(),
        json!({"objective":"Ship v2","status":"active","tokensUsed":10,"timeUsedSeconds":3})
    );
    x.observe(
        &json!({"method":"thread/goal/updated","params":{"threadId":"t","turnId":null,"goal":{"objective":"Ship v2","status":"budgetLimited","tokenBudget":500}}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    assert_eq!(
        store.get("s").unwrap().goal.unwrap().status,
        "budgetLimited"
    );
    // Another thread's (a subagent's) goal is not ours.
    x.observe(
        &json!({"method":"thread/goal/cleared","params":{"threadId":"child"}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    assert!(store.get("s").unwrap().goal.is_some());
    x.observe(
        &json!({"method":"thread/goal/cleared","params":{"threadId":"t"}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    assert!(store.get("s").unwrap().goal.is_none());

    let (reply, mut verdict) = oneshot::channel();
    x.control(
        CodexControl {
            op: CodexOp::SetGoal {
                objective: Some("Do it".into()),
                status: None,
                token_budget: Some(None),
            },
            reply,
        },
        &tx,
        Some("t"),
    );
    let set = drain(&mut rx).pop().unwrap();
    assert_eq!(set["method"], "thread/goal/set");
    assert_eq!(
        set["params"],
        json!({"threadId":"t","objective":"Do it","tokenBudget":null})
    );
    x.intercept(
        &json!({"id":set["id"],"result":{"goal":{"objective":"Do it","status":"active","tokenBudget":null}}}),
        &store,
        &conv,
        &tx,
        Some("t"),
    );
    assert!(verdict.try_recv().unwrap().is_ok());
    assert_eq!(store.get("s").unwrap().goal.unwrap().objective, "Do it");
    // Without a thread, a control is refused rather than queued forever.
    let (reply, mut verdict) = oneshot::channel();
    x.control(
        CodexControl {
            op: CodexOp::ClearGoal,
            reply,
        },
        &tx,
        None,
    );
    assert!(verdict.try_recv().unwrap().is_err());
}

#[test]
fn review_and_rename_send_codex_shapes() {
    let (store, conv, mut x, mut rx, tx, _) = fixture(false);
    let (reply, mut verdict) = oneshot::channel();
    x.control(
        CodexControl {
            op: CodexOp::Review {
                target: json!({"type":"baseBranch","branch":"main"}),
                delivery: None,
            },
            reply,
        },
        &tx,
        Some("t"),
    );
    let review = drain(&mut rx).pop().unwrap();
    assert_eq!(review["method"], "review/start");
    assert_eq!(
        review["params"],
        json!({"threadId":"t","target":{"type":"baseBranch","branch":"main"}})
    );
    x.intercept(
        &json!({"id":review["id"],"result":{"turn":{"id":"turn_9"},"reviewThreadId":"t"}}),
        &store,
        &conv,
        &tx,
        Some("t"),
    );
    assert_eq!(verdict.try_recv().unwrap().unwrap()["reviewThreadId"], "t");

    let (reply, mut verdict) = oneshot::channel();
    x.control(
        CodexControl {
            op: CodexOp::SetThreadName {
                name: "Auth fix".into(),
            },
            reply,
        },
        &tx,
        Some("t"),
    );
    let name = drain(&mut rx).pop().unwrap();
    assert_eq!(name["params"], json!({"threadId":"t","name":"Auth fix"}));
    x.intercept(
        &json!({"id":name["id"],"result":{}}),
        &store,
        &conv,
        &tx,
        Some("t"),
    );
    assert!(verdict.try_recv().unwrap().is_ok());
    assert_eq!(
        store.get("s").unwrap().thread_name.as_deref(),
        Some("Auth fix")
    );
    // The TUI's /rename (or its automatic title) arrives as a notification.
    x.observe(
        &json!({"method":"thread/name/updated","params":{"threadId":"t","threadName":"Renamed in TUI"}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    assert_eq!(
        store.get("s").unwrap().thread_name.as_deref(),
        Some("Renamed in TUI")
    );
}

#[test]
fn windows_sandbox_readiness_warnings_and_setup() {
    let (store, conv, x, mut rx, tx, logs) = fixture(false);
    let mut x = x.with_platform(true, logs);
    x.startup(&tx);
    let ready = drain(&mut rx).pop().unwrap();
    assert_eq!(ready["method"], "windowsSandbox/readiness");
    assert!(ready.get("params").is_none(), "readiness takes no params");
    x.intercept(
        &json!({"id":ready["id"],"result":{"status":"notConfigured"}}),
        &store,
        &conv,
        &tx,
        None,
    );
    let ws = store.get("s").unwrap().windows_sandbox.unwrap();
    assert_eq!((ws.ready, ws.status.as_str()), (false, "notConfigured"));
    assert!(notices(&conv)[0].contains("is not set up"));

    let (reply, mut verdict) = oneshot::channel();
    x.control(
        CodexControl {
            op: CodexOp::WindowsSandboxSetup {
                mode: "elevated".into(),
            },
            reply,
        },
        &tx,
        None,
    );
    let setup = drain(&mut rx).pop().unwrap();
    assert_eq!(setup["params"], json!({"mode":"elevated","cwd":"/work"}));
    x.intercept(
        &json!({"id":setup["id"],"result":{"started":true}}),
        &store,
        &conv,
        &tx,
        None,
    );
    assert_eq!(
        verdict.try_recv().unwrap().unwrap(),
        json!({"started":true})
    );
    assert_eq!(
        store.get("s").unwrap().windows_sandbox.unwrap().status,
        "settingUp"
    );
    x.observe(
        &json!({"method":"windowsSandbox/setupCompleted","params":{"mode":"elevated","success":true,"error":null}}),
        &store,
        &conv,
        &tx,
        None,
        false,
    );
    let again = drain(&mut rx).pop().unwrap();
    assert_eq!(again["method"], "windowsSandbox/readiness");
    x.intercept(
        &json!({"id":again["id"],"result":{"status":"ready"}}),
        &store,
        &conv,
        &tx,
        None,
    );
    assert!(store.get("s").unwrap().windows_sandbox.unwrap().ready);
    assert!(notices(&conv).last().unwrap().contains("is ready"));

    x.observe(
        &json!({"method":"windows/worldWritableWarning","params":{"samplePaths":["C:\\Temp"],"extraCount":2,"failedScan":false}}),
        &store,
        &conv,
        &tx,
        None,
        false,
    );
    let ws = store.get("s").unwrap().windows_sandbox.unwrap();
    assert!(ws.detail.unwrap().contains("C:\\Temp (+2 more)"));

    // Not Windows: setup is refused here, never sent.
    let (store2, _c, mut other, mut rx2, tx2, _) = fixture(false);
    let (reply, mut verdict) = oneshot::channel();
    other.control(
        CodexControl {
            op: CodexOp::WindowsSandboxSetup {
                mode: "elevated".into(),
            },
            reply,
        },
        &tx2,
        Some("t"),
    );
    assert!(drain(&mut rx2).is_empty());
    assert!(verdict
        .try_recv()
        .unwrap()
        .unwrap_err()
        .contains("only to Codex running on Windows"));
    assert!(store2.get("s").unwrap().windows_sandbox.is_none());
}

fn command_item(id: &str, process: &str, source: &str) -> Value {
    json!({"threadId":"t","turnId":"u1","item":{"type":"commandExecution","id":id,"command":"npm run dev","cwd":"/work","processId":process,"source":source,"status":"inProgress","commandActions":[]}})
}

#[test]
fn a_terminal_still_running_at_turn_end_becomes_a_background_task_with_a_log() {
    let (store, conv, mut x, mut rx, tx, logs) = fixture(false);
    let mode = store.get("s").unwrap().mode;
    let obs = |x: &mut Extras, v: Value| x.observe(&v, &store, &conv, &tx, Some("t"), true);
    // A short command finishes inside its turn: never a background task.
    obs(
        &mut x,
        json!({"method":"item/started","params":command_item("quick","7","unifiedExecStartup")}),
    );
    obs(
        &mut x,
        json!({"method":"item/completed","params":{"threadId":"t","item":{"type":"commandExecution","id":"quick","status":"completed","exitCode":0}}}),
    );
    obs(
        &mut x,
        json!({"method":"item/started","params":command_item("dev","42","unifiedExecStartup")}),
    );
    obs(
        &mut x,
        json!({"method":"item/commandExecution/outputDelta","params":{"threadId":"t","turnId":"u1","itemId":"dev","delta":"listening on :3000\n"}}),
    );
    assert!(store.get("s").unwrap().background_task_list.is_empty());
    obs(
        &mut x,
        json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"u1","status":"completed"}}}),
    );
    let row = store.get("s").unwrap();
    assert_eq!(row.background_tasks, 1);
    let task = &row.background_task_list[0];
    assert_eq!(
        (
            task.id.as_str(),
            task.task_type.as_str(),
            task.status.as_str()
        ),
        ("codex-42", "local_bash", "running")
    );
    assert_eq!(task.description.as_deref(), Some("npm run dev"));
    assert!(task.has_output);
    let wire = serde_json::to_value(task).unwrap();
    assert!(
        wire.get("outputFile").is_none() && wire.get("output_file").is_none(),
        "no path on the wire"
    );
    obs(
        &mut x,
        json!({"method":"item/commandExecution/outputDelta","params":{"threadId":"t","itemId":"dev","delta":"GET / 200\n"}}),
    );
    let log = bg::read_output(task.output_file.as_ref().unwrap(), Some(0), 1024).unwrap();
    assert_eq!(log.text, "listening on :3000\nGET / 200\n");
    assert!(
        drain(&mut rx)
            .iter()
            .all(|v| v["method"] != "thread/backgroundTerminals/list"),
        "list is experimental"
    );
    // The process exits later; the row closes with its exit code.
    obs(
        &mut x,
        json!({"method":"item/completed","params":{"threadId":"t","item":{"type":"commandExecution","id":"dev","status":"failed","exitCode":130}}}),
    );
    let row = store.get("s").unwrap();
    assert_eq!(row.background_tasks, 0);
    assert_eq!(row.background_task_list[0].status, "failed");
    assert_eq!(
        row.background_task_list[0].summary.as_deref(),
        Some("exit code 130")
    );
    assert_eq!(row.mode, mode, "background terminals never move the mode");
    let _ = std::fs::remove_dir_all(logs);
}

#[test]
fn stdin_interaction_promotes_and_stop_needs_the_opt_in() {
    let (store, conv, mut x, mut rx, tx, logs) = fixture(false);
    x.observe(
        &json!({"method":"item/started","params":command_item("py","9","unifiedExecStartup")}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    x.observe(
        &json!({"method":"item/commandExecution/terminalInteraction","params":{"threadId":"t","turnId":"u1","itemId":"py","processId":"9","stdin":"print(1)\n"}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    assert_eq!(
        store.get("s").unwrap().background_task_list[0].id,
        "codex-9"
    );
    drain(&mut rx);
    let (reply, mut verdict) = oneshot::channel();
    x.stop_task(
        ManagedTaskStop {
            task_id: "codex-9".into(),
            reply,
        },
        &tx,
        Some("t"),
    );
    assert!(verdict
        .try_recv()
        .unwrap()
        .unwrap_err()
        .contains("codex.experimentalApi"));
    assert!(drain(&mut rx).is_empty());
    let _ = std::fs::remove_dir_all(logs);
}

#[test]
fn experimental_list_reconciles_and_terminate_stops_a_terminal() {
    let (store, conv, mut x, mut rx, tx, logs) = fixture(true);
    x.observe(
        &json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"u1","status":"completed"}}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    let list = drain(&mut rx)
        .into_iter()
        .find(|v| v["method"] == "thread/backgroundTerminals/list")
        .unwrap();
    assert_eq!(list["params"], json!({"threadId":"t"}));
    x.intercept(
        &json!({"id":list["id"],"result":{"data":[{"itemId":"old","processId":"5","command":"tail -f log","cwd":"/work","osPid":null,"cpuPercent":null,"rssKb":null}],"nextCursor":null}}),
        &store,
        &conv,
        &tx,
        Some("t"),
    );
    let row = store.get("s").unwrap();
    assert_eq!(row.background_task_list[0].id, "codex-5");
    assert_eq!(
        row.background_task_list[0].description.as_deref(),
        Some("tail -f log")
    );

    let (reply, mut verdict) = oneshot::channel();
    x.stop_task(
        ManagedTaskStop {
            task_id: "codex-5".into(),
            reply,
        },
        &tx,
        Some("t"),
    );
    let term = drain(&mut rx).pop().unwrap();
    assert_eq!(term["method"], "thread/backgroundTerminals/terminate");
    assert_eq!(term["params"], json!({"threadId":"t","processId":"5"}));
    x.intercept(
        &json!({"id":term["id"],"result":{"terminated":true}}),
        &store,
        &conv,
        &tx,
        Some("t"),
    );
    assert_eq!(verdict.try_recv().unwrap(), Ok(()));
    let row = store.get("s").unwrap();
    assert_eq!(
        (
            row.background_task_list[0].status.as_str(),
            row.background_tasks
        ),
        ("stopped", 0)
    );
    // A late failed item/completed does not resurrect or rewrite it.
    x.observe(
        &json!({"method":"item/completed","params":{"threadId":"t","item":{"type":"commandExecution","id":"old","status":"failed","exitCode":143}}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    assert_eq!(
        store.get("s").unwrap().background_task_list[0].status,
        "stopped"
    );

    // A build without the method: the stop answers why.
    x.observe(
        &json!({"method":"item/started","params":command_item("b","6","unifiedExecStartup")}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    x.observe(
        &json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"u2"}}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    drain(&mut rx);
    let (reply, mut verdict) = oneshot::channel();
    x.stop_task(
        ManagedTaskStop {
            task_id: "codex-6".into(),
            reply,
        },
        &tx,
        Some("t"),
    );
    let term = drain(&mut rx).pop().unwrap();
    x.intercept(
        &json!({"id":term["id"],"error":{"code":-32601,"message":"Method not found"}}),
        &store,
        &conv,
        &tx,
        Some("t"),
    );
    assert_eq!(
        verdict.try_recv().unwrap(),
        Err("this Codex build does not support thread/backgroundTerminals/terminate".into())
    );
    assert_eq!(store.get("s").unwrap().background_tasks, 1, "still running");
    let _ = std::fs::remove_dir_all(logs);
}

#[test]
fn terminal_task_ids_are_plain_segments() {
    assert_eq!(terminal_task_id("42", "call_1"), "codex-42");
    let odd = terminal_task_id("a/b c", "call:xyz");
    assert!(bg::valid_task_id(&odd), "{odd}");
    assert_eq!(odd, "codex-callxyz");
}
