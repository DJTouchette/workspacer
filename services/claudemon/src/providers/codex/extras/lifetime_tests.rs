use super::terminals::MAX_SESSION_LOGS;
use super::*;
use crate::session::background_tasks as bg;
use crate::session::codex_access::LiveCodexAccess;
use crate::session::conversation::ConversationItem;
use workspacer_kernel::CodexAccess;

fn setup(experimental: bool) -> (SessionStore, ConversationStore, Extras, PathBuf) {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.register_managed("s", "/work", "codex");
    let logs = std::env::current_dir()
        .unwrap()
        .join("target")
        .join(format!("codex-extras-logs-{}", uuid::Uuid::new_v4()))
        .join("s");
    let extras = Extras::new(
        "s",
        "/work",
        experimental,
        collaboration_seed(Some("gpt-5.5"), Some("high")),
    )
    .with_platform(false, logs.clone());
    (store, conv, extras, logs)
}

fn plan_mode() -> Value {
    json!({"mode":"plan","settings":{"model":"gpt-5.5","reasoning_effort":"medium","developer_instructions":null}})
}

#[test]
fn a_thread_resumed_in_plan_mode_stays_in_it_and_leaving_says_default() {
    let (store, conv, mut x, _) = setup(true);
    x.collaboration.available.store(true, Ordering::Relaxed);
    let (tx, _rx) = mpsc::unbounded_channel();
    x.observe(
        &json!({"id":2,"result":{"model":"gpt-5.5","thread":{"id":"t"},"collaborationMode":plan_mode()}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    assert!(x.collaboration.is_plan());
    assert_eq!(
        store.get("s").unwrap().collaboration_mode.as_deref(),
        Some("plan")
    );
    // The user picks ask: the next turn must leave plan explicitly.
    x.collaboration.set_plan(false);
    let mut params = json!({});
    stamp_turn(&mut params, Some(&x.collaboration));
    assert_eq!(params["collaborationMode"]["mode"], "default");
}

#[test]
fn a_tui_side_mode_change_arrives_with_thread_settings() {
    let (store, conv, mut x, _) = setup(false);
    let (tx, _rx) = mpsc::unbounded_channel();
    let settings = |mode: Value| json!({"method":"thread/settings/updated","params":{"threadId":"t","threadSettings":{"model":"gpt-5.5","collaborationMode":mode}}});
    x.observe(&settings(plan_mode()), &store, &conv, &tx, Some("t"), true);
    assert!(x.collaboration.is_plan());
    // Without the opt-in a plan thread is still shown as such.
    assert_eq!(
        store.get("s").unwrap().collaboration_mode.as_deref(),
        Some("plan")
    );
    x.observe(
        &settings(json!({"mode":"default","settings":{"model":"gpt-5.5"}})),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    assert!(!x.collaboration.is_plan());
    assert!(!x.collaboration.engaged.load(Ordering::Relaxed));
    assert_eq!(store.get("s").unwrap().collaboration_mode, None);
}

#[test]
fn a_late_turn_response_with_id_101_is_not_a_thread_result() {
    let (store, conv, mut x, _) = setup(false);
    let (tx, _rx) = mpsc::unbounded_channel();
    let started = json!({"id":101,"result":{"model":"gpt-5.5","thread":{"id":"t","name":"First"}}});
    x.observe(&started, &store, &conv, &tx, Some("t"), true);
    assert_eq!(
        store.get("s").unwrap().thread_name.as_deref(),
        Some("First")
    );
    // Ours again later — never re-applied; a turn result is never one.
    x.observe(
        &json!({"id":101,"result":{"model":"other","thread":{"id":"t","name":"Second"}}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    x.observe(
        &json!({"id":2,"result":{"turn":{"id":"u"}}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    assert_eq!(
        store.get("s").unwrap().thread_name.as_deref(),
        Some("First")
    );
    assert_eq!(
        x.collaboration.model.lock().unwrap().as_deref(),
        Some("gpt-5.5")
    );
}

#[test]
fn relayed_codex_errors_are_bounded() {
    let long = "x".repeat(5_000);
    let text = rpc_error("thread/goal/set", &json!({"code":-32603,"message":long}));
    assert!(text.len() < MAX_ERROR_TEXT + 64, "{}", text.len());
    assert!(text.ends_with('…'));
    assert_eq!(
        rpc_error(
            "review/start",
            &json!({"code":-32600,"message":"Invalid request: unknown variant `review/start`, expected one of `initialize`"})
        ),
        "this Codex build does not support review/start"
    );
}

fn notices(conv: &ConversationStore) -> usize {
    conv.snapshot("s")
        .map(|(_, items)| items)
        .unwrap_or_default()
        .into_iter()
        .filter(|i| matches!(i, ConversationItem::AssistantNotice { .. }))
        .count()
}

#[test]
fn sandbox_notices_only_for_sandboxed_sessions_and_once() {
    let (store, conv, x, logs) = setup(false);
    let mut x = x.with_platform(true, logs);
    let access = LiveCodexAccess::new(CodexAccess::Full);
    x.watch_access(access.clone(), true);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let answer = |x: &mut Extras, rx: &mut mpsc::UnboundedReceiver<Value>, status: &str| {
        x.startup(&tx);
        let req = rx.try_recv().unwrap();
        x.intercept(
            &json!({"id":req["id"],"result":{"status":status}}),
            &store,
            &conv,
            &tx,
            None,
        );
    };
    answer(&mut x, &mut rx, "notConfigured");
    assert_eq!(notices(&conv), 0, "bypassed: not news");
    assert!(!store.get("s").unwrap().windows_sandbox.unwrap().ready);
    let warn = json!({"method":"windows/worldWritableWarning","params":{"samplePaths":["C:\\\\T"],"extraCount":0,"failedScan":false}});
    x.observe(&warn, &store, &conv, &tx, None, false);
    assert_eq!(notices(&conv), 0);
    access.set(CodexAccess::Ask);
    store.set_windows_sandbox("s", None);
    answer(&mut x, &mut rx, "notConfigured");
    assert_eq!(notices(&conv), 1);
    store.set_windows_sandbox("s", None);
    answer(&mut x, &mut rx, "updateRequired");
    assert_eq!(notices(&conv), 1, "at most once per session");
    x.observe(&warn, &store, &conv, &tx, None, false);
    x.observe(&warn, &store, &conv, &tx, None, false);
    assert_eq!(notices(&conv), 2);
}

fn started(id: &str, process: &str) -> Value {
    json!({"method":"item/started","params":{"threadId":"t","item":{"type":"commandExecution","id":id,"command":"run","processId":process,"source":"unifiedExecStartup","status":"inProgress"}}})
}

#[test]
fn logs_leave_with_their_row_and_with_the_driver() {
    let (store, conv, mut x, logs) = setup(false);
    let (tx, _rx) = mpsc::unbounded_channel();
    let obs = |x: &mut Extras, v: Value| x.observe(&v, &store, &conv, &tx, Some("t"), true);
    // More finished terminals than the row cap: the oldest rows go, and
    // their logs with them.
    for n in 0..(bg::MAX_TASKS + 3) {
        let id = format!("i{n}");
        obs(&mut x, started(&id, &n.to_string()));
        obs(
            &mut x,
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":id}}}),
        );
        obs(
            &mut x,
            json!({"method":"item/completed","params":{"threadId":"t","item":{"type":"commandExecution","id":id,"status":"completed","exitCode":0}}}),
        );
    }
    let rows = store.get("s").unwrap().background_task_list;
    assert_eq!(rows.len(), bg::MAX_TASKS);
    let files = std::fs::read_dir(&logs).unwrap().count();
    assert_eq!(files, bg::MAX_TASKS, "evicted rows' logs removed");
    drop(x);
    assert!(!logs.exists(), "the driver's end removes its logs");
    let _ = std::fs::remove_dir_all(logs.parent().unwrap());
}

#[test]
fn a_session_s_logs_are_capped_in_total() {
    let (store, conv, mut x, logs) = setup(false);
    let (tx, _rx) = mpsc::unbounded_channel();
    x.logged_total = MAX_SESSION_LOGS - 4;
    x.observe(&started("a", "1"), &store, &conv, &tx, Some("t"), true);
    x.observe(
        &json!({"method":"item/commandExecution/outputDelta","params":{"threadId":"t","itemId":"a","delta":"0123456789"}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    x.observe(
        &json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"u"}}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    x.observe(
        &json!({"method":"item/commandExecution/outputDelta","params":{"threadId":"t","itemId":"a","delta":"more"}}),
        &store,
        &conv,
        &tx,
        Some("t"),
        true,
    );
    let log = logs.join("codex-1.output");
    assert_eq!(std::fs::read(&log).unwrap(), b"0123");
    drop(x);
    let _ = std::fs::remove_dir_all(logs.parent().unwrap());
}

/// Codex starts a goal's turns itself, at whatever the thread was last told.
#[test]
fn a_goal_or_review_waits_for_a_lower_level_to_reach_the_thread() {
    let (store, conv, mut x, _) = setup(false);
    let access = LiveCodexAccess::new(CodexAccess::Full);
    x.watch_access(access.clone(), true);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let goal = json!({"method":"thread/goal/updated","params":{"threadId":"t",
        "goal":{"objective":"ship","status":"active"}}});
    x.observe(&goal, &store, &conv, &tx, Some("t"), false);
    assert!(rx.try_recv().is_err());
    access.set(CodexAccess::ReadOnly);
    x.hold_goal(&conv, &tx, Some("t"));
    let sent = rx.try_recv().unwrap();
    assert_eq!(sent["method"], "thread/goal/set");
    assert_eq!(sent["params"]["status"], "paused");
    assert_eq!(notices(&conv), 1);
    let mut ask = |x: &mut Extras, op: CodexOp| {
        let (reply, mut answer) = tokio::sync::oneshot::channel();
        x.control(CodexControl { op, reply }, &tx, Some("t"));
        (rx.try_recv().ok(), answer.try_recv().ok())
    };
    let set = |status: &str| CodexOp::SetGoal {
        objective: None,
        status: Some(status.into()),
        token_budget: None,
    };
    let (sent, answer) = ask(&mut x, set("active"));
    assert!(
        sent.is_none()
            && answer
                .unwrap()
                .unwrap_err()
                .contains("send a message first")
    );
    assert!(ask(&mut x, set("paused")).0.is_some());
    // The next `turn/start` told the thread.
    access.told(CodexAccess::ReadOnly);
    assert!(ask(&mut x, set("active")).0.is_some());
}

#[test]
fn extra_folders_of_the_users_configuration_are_told_at_own_folder_only() {
    let (store, conv, mut x, _) = setup(false);
    let access = LiveCodexAccess::new(CodexAccess::Ask);
    x.watch_access(access.clone(), true);
    let (tx, mut rx) = mpsc::unbounded_channel();
    x.check_extra_folders(&tx);
    assert!(rx.try_recv().is_err(), "only at that level");
    access.set(CodexAccess::Workspace);
    for (roots, told) in [(json!([]), 0), (json!(["/srv"]), 1)] {
        x.check_extra_folders(&tx);
        let sent = rx.try_recv().unwrap();
        assert_eq!(sent["method"], "config/read");
        let answer = json!({"id":sent["id"],"result":{"config":
            {"sandbox_workspace_write":{"writable_roots":roots}}}});
        assert!(x.intercept(&answer, &store, &conv, &tx, Some("t")));
        assert_eq!(notices(&conv), told);
    }
}
