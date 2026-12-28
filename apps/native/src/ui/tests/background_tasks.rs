//! Background tasks: the title-bar chip, the task list, a following log,
//! agents opening as their own chat, and a confirmed stop.
use super::*;
use wks_native::requests::RequestState;

fn task_rows() -> serde_json::Value {
    serde_json::json!([
        {"id":"sh1","taskType":"local_bash","status":"running","description":"npm run dev",
         "startedAt":1,"hasOutput":true,"pid":4242},
        {"id":"ag1","taskType":"local_agent","status":"running","description":"explore the repo",
         "startedAt":2,"subagentId":"ag1"},
        {"id":"old","taskType":"local_bash","status":"completed","description":"cargo build",
         "startedAt":1,"endedAt":5,"hasOutput":true}
    ])
}

/// Session `a` with the given daemon task fields.
fn with_tasks(fields: serde_json::Value) -> View {
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].merge(&fields);
    view
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
    });
    visual.run_until_parked();
}

fn click(visual: &mut VisualTestContext, selector: &str) {
    let at = bounds_of(visual, selector).center();
    visual.simulate_click(at, gpui::Modifiers::default());
    visual.run_until_parked();
}

fn drain(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<Command> {
    std::iter::from_fn(|| commands.try_effect().ok()).collect()
}

fn log_request(commands: &[Command]) -> Option<Option<u64>> {
    commands.iter().find_map(|c| match c {
        Command::Request(ContextRequest::Sessions(SessionsRequest::TaskOutput {
            session,
            task,
            offset,
            ..
        })) if session == "a" && task == "sh1" => Some(*offset),
        _ => None,
    })
}

/// The controller's answer to a log read, folded into the view.
fn log_answer(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    number: u64,
    offset: Option<u64>,
    value: serde_json::Value,
) {
    let mut view = (*workspace.read_with(visual, |this, _| this.view.clone())).clone();
    view.put_request(RequestState {
        number,
        request: SessionsRequest::TaskOutput {
            session: "a".into(),
            task: "sh1".into(),
            source: wks_native::sessions::background_tasks::Source::Task,
            offset,
        }
        .into(),
        loading: false,
        value: Arc::new(value),
        error: None,
    });
    show(workspace, visual, view);
}

#[gpui::test]
fn the_chip_counts_running_tasks_and_hides_without_any(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, state("a"));
    assert!(
        visual.debug_bounds("title-tasks").is_none(),
        "no work, no chip"
    );
    show(
        &workspace,
        &mut visual,
        with_tasks(serde_json::json!({"background_tasks":2,"background_task_list":task_rows()})),
    );
    assert!(visual.debug_bounds("title-tasks").is_some());
    let running = workspace.read_with(&visual, |this, _| {
        wks_native::sessions::background_tasks::running(&this.view.sessions.roster[0].tasks)
    });
    assert_eq!(running, 2, "the finished build does not count");
}

#[gpui::test]
fn a_pty_session_shows_its_count_and_says_why_there_is_no_list(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(
        &workspace,
        &mut visual,
        with_tasks(serde_json::json!({"backgroundTasks":3})),
    );
    click(&mut visual, "title-tasks");
    assert!(visual.debug_bounds("tasks-empty").is_some());
    assert!(visual.debug_bounds("task-row-sh1").is_none());
}

#[gpui::test]
fn a_shell_log_reads_the_tail_then_follows_from_where_it_stopped(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    // Wide enough that the panel docks beside the conversation.
    visual.simulate_resize(gpui::size(px(1400.), px(800.)));
    show(
        &workspace,
        &mut visual,
        with_tasks(serde_json::json!({"background_tasks":2,"background_task_list":task_rows()})),
    );
    click(&mut visual, "rail-live-tasks");
    assert!(
        visual.debug_bounds("tasks-panel").is_some(),
        "docked when it fits"
    );
    assert!(visual.debug_bounds("tasks-backdrop").is_none());
    for row in ["task-row-sh1", "task-row-ag1", "task-row-old"] {
        assert!(visual.debug_bounds(row).is_some(), "{row}");
    }
    drain(&mut commands);
    click(&mut visual, "task-row-sh1");
    assert_eq!(
        log_request(&drain(&mut commands)),
        Some(None),
        "the first read asks for the tail"
    );
    assert!(visual.debug_bounds("task-log-empty").is_some());
    log_answer(
        &workspace,
        &mut visual,
        5,
        None,
        serde_json::json!({"session_id":"a","task_id":"sh1","offset":0,"next_offset":12,
            "size":12,"text":"ready\nGET /\n","running":true,"status":"running","done":false,
            "process":{"pid":4242,"alive":true,"cpu_percent":1.5,"rss_bytes":1048576}}),
    );
    assert!(visual.debug_bounds("task-log-lines").is_some());
    assert!(visual.debug_bounds("task-log-process").is_some());
    let lines = workspace.read_with(&visual, |this, _| this.tasks.log.clone().unwrap());
    assert_eq!(lines.lines(), ["ready", "GET /"]);
    // The clock's next read continues from the end of what was read.
    visual.update(|_, cx| workspace.update(cx, |this, cx| this.poll_task_log(cx)));
    assert_eq!(log_request(&drain(&mut commands)), Some(Some(12)));
    log_answer(
        &workspace,
        &mut visual,
        6,
        Some(12),
        serde_json::json!({"session_id":"a","task_id":"sh1","offset":12,"next_offset":20,
            "size":20,"text":"GET /a\n","running":true,"status":"running","done":false}),
    );
    let log = workspace.read_with(&visual, |this, _| this.tasks.log.clone().unwrap());
    assert_eq!(log.lines(), ["ready", "GET /", "GET /a"]);
    // Back to the list.
    click(&mut visual, "tasks-back");
    assert!(visual.debug_bounds("task-row-sh1").is_some());
    click(&mut visual, "tasks-close");
    // (debug_bounds can outlive an element by a frame; the state is the truth.)
    assert!(!workspace.read_with(&visual, |this, _| this.tasks.open));
}

#[gpui::test]
fn a_redirected_shell_follows_its_log_file_and_can_switch_back(cx: &mut TestAppContext) {
    use wks_native::sessions::background_tasks::Source;
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(gpui::size(px(1400.), px(800.)));
    let rows = serde_json::json!([
        {"id":"sh1","taskType":"local_bash","status":"running",
         "description":"$log = \"C:\\x\\deploy.log\"; deploy *> $log; \"rc=$LASTEXITCODE\"",
         "startedAt":1,"hasOutput":true,"redirectFile":"deploy.log"}
    ]);
    show(
        &workspace,
        &mut visual,
        with_tasks(serde_json::json!({"background_tasks":1,"background_task_list":rows})),
    );
    click(&mut visual, "rail-live-tasks");
    drain(&mut commands);
    let source = |commands: &[Command]| {
        commands.iter().find_map(|c| match c {
            Command::Request(ContextRequest::Sessions(SessionsRequest::TaskOutput {
                source,
                ..
            })) => Some(*source),
            _ => None,
        })
    };
    click(&mut visual, "task-row-sh1");
    assert_eq!(
        source(&drain(&mut commands)),
        Some(Source::Redirect),
        "the redirected file is where the output is"
    );
    assert!(visual.debug_bounds("task-log-source").is_some());

    // An answer for the task file does not land in the redirected log.
    log_answer(
        &workspace,
        &mut visual,
        3,
        None,
        serde_json::json!({"session_id":"a","task_id":"sh1","offset":0,"next_offset":5,
            "size":5,"text":"rc=0\n","running":true,"status":"running","done":false}),
    );
    let log = workspace.read_with(&visual, |this, _| this.tasks.log.clone().unwrap());
    assert!(log.text.is_empty());

    click(&mut visual, "task-log-switch");
    assert_eq!(source(&drain(&mut commands)), Some(Source::Task));
    let log = workspace.read_with(&visual, |this, _| this.tasks.log.clone().unwrap());
    assert_eq!(log.source, Source::Task);
    click(&mut visual, "task-log-switch");
    assert_eq!(source(&drain(&mut commands)), Some(Source::Redirect));
}

#[gpui::test]
fn an_agent_task_opens_its_own_conversation(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(gpui::size(px(1400.), px(800.)));
    show(
        &workspace,
        &mut visual,
        with_tasks(serde_json::json!({"background_tasks":2,"background_task_list":task_rows()})),
    );
    click(&mut visual, "rail-live-tasks");
    drain(&mut commands);
    click(&mut visual, "task-row-ag1");
    let issued = drain(&mut commands);
    assert!(
        issued.iter().any(|c| matches!(c,
            Command::ViewChild(Some(t)) if t.parent == "a" && t.agent == "ag1")),
        "expected command not issued"
    );
    assert_eq!(log_request(&issued), None, "agents have no log here");
}

#[gpui::test]
fn stopping_asks_first_and_sends_the_task_stop(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(gpui::size(px(1400.), px(800.)));
    show(
        &workspace,
        &mut visual,
        with_tasks(serde_json::json!({"background_tasks":2,"background_task_list":task_rows()})),
    );
    click(&mut visual, "rail-live-tasks");
    assert!(
        visual.debug_bounds("task-stop-old").is_none(),
        "a finished task offers no stop"
    );
    drain(&mut commands);
    click(&mut visual, "task-stop-sh1");
    let none = drain(&mut commands);
    assert!(
        !none.iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Sessions(SessionsRequest::TaskStop { .. }))
        )),
        "the first click only asks"
    );
    click(&mut visual, "task-stop-confirm-sh1");
    let issued = drain(&mut commands);
    assert!(
        issued.iter().any(|c| matches!(c,
            Command::Request(ContextRequest::Sessions(SessionsRequest::TaskStop { session, task })) if session == "a" && task == "sh1")),
        "expected command not issued"
    );
    // The stop's answer surfaces as a notice in the panel.
    let mut view = (*workspace.read_with(&visual, |this, _| this.view.clone())).clone();
    view.put_request(RequestState {
        number: 9,
        request: SessionsRequest::TaskStop {
            session: "a".into(),
            task: "sh1".into(),
        }
        .into(),
        loading: false,
        value: Arc::new(serde_json::json!({"ok":true})),
        error: None,
    });
    show(&workspace, &mut visual, view);
    assert!(visual.debug_bounds("tasks-notice").is_some());
}

#[gpui::test]
fn narrow_windows_show_the_panel_as_a_sheet(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    show(
        &workspace,
        &mut visual,
        with_tasks(serde_json::json!({"background_tasks":1,"background_task_list":task_rows()})),
    );
    click(&mut visual, "title-tasks");
    assert!(visual.debug_bounds("tasks-sheet").is_some());
    assert!(visual.debug_bounds("tasks-panel").is_none());
}

/// The answer to a diagnosis, folded into the view.
fn diagnosis_answer(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    subject: wks_native::shell::diagnose::Subject,
    value: serde_json::Value,
) {
    let mut view = (*workspace.read_with(visual, |this, _| this.view.clone())).clone();
    view.put_request(RequestState {
        number: 9,
        request: ShellRequest::Diagnose(subject).into(),
        loading: false,
        value: Arc::new(value),
        error: None,
    });
    show(workspace, visual, view);
}

#[gpui::test]
fn diagnose_sends_the_open_log_and_offers_an_issue_for_our_bugs(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    // Demo workspaces never call the hub, so Diagnose stays hidden there.
    visual.update(|_, cx| workspace.update(cx, |this, _| this.demo = false));
    visual.simulate_resize(gpui::size(px(1400.), px(800.)));
    show(
        &workspace,
        &mut visual,
        with_tasks(serde_json::json!({"background_tasks":2,"background_task_list":task_rows()})),
    );
    click(&mut visual, "rail-live-tasks");
    click(&mut visual, "task-row-sh1");
    log_answer(
        &workspace,
        &mut visual,
        5,
        None,
        serde_json::json!({"session_id":"a","task_id":"sh1","offset":0,"next_offset":0,
            "size":0,"text":"","running":true,"status":"running","done":false,
            "waiting":"the CLI has not named this task's log file yet"}),
    );
    drain(&mut commands);
    click(&mut visual, "task-log-diagnose");
    let subject = drain(&mut commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Request(ContextRequest::Shell(ShellRequest::Diagnose(subject))) => {
                Some(subject)
            }
            _ => None,
        })
        .expect("Diagnose asks the hub");
    assert!(subject.title.contains("npm run dev"), "{}", subject.title);
    assert!(
        subject
            .details
            .contains("Daemon is waiting because: the CLI has not named this task's log file yet"),
        "{}",
        subject.details
    );
    assert!(visual.debug_bounds("diagnosis-card").is_some());
    assert!(visual.debug_bounds("diagnosis-loading").is_some());

    diagnosis_answer(
        &workspace,
        &mut visual,
        subject.clone(),
        serde_json::json!({"ok":true,"provider":"claude","model":"sonnet",
            "text":"## What happened\nNo log yet.\n## Likely cause\nThe CLI never named it.\n## What to try\n1. Wait.",
            "workspacerBug":true,"issueTitle":"Task log never named"}),
    );
    assert!(visual.debug_bounds("diagnosis-loading").is_none());
    assert!(visual.debug_bounds("diagnosis-copy").is_some());
    assert!(
        visual.debug_bounds("diagnosis-report").is_some(),
        "our bug: offer the issue"
    );

    diagnosis_answer(
        &workspace,
        &mut visual,
        subject.clone(),
        serde_json::json!({"ok":true,"provider":"claude","model":"sonnet",
            "text":"## What happened\nYour test failed.\n## Likely cause\nAn assertion.\n## What to try\n1. Fix it.",
            "workspacerBug":false}),
    );
    assert!(
        visual.debug_bounds("diagnosis-report").is_none(),
        "not ours: no issue"
    );

    diagnosis_answer(
        &workspace,
        &mut visual,
        subject,
        serde_json::json!({"ok":false,"provider":"claude","model":"sonnet","error":"limited"}),
    );
    assert!(visual.debug_bounds("diagnosis-error").is_some());
    click(&mut visual, "diagnosis-close");
    assert!(workspace.read_with(&visual, |this, _| this.extras.diagnosis.is_none()));
}

#[gpui::test]
fn switching_to_another_session_closes_the_panel(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(gpui::size(px(1400.), px(800.)));
    let on_a =
        with_tasks(serde_json::json!({"background_tasks":2,"background_task_list":task_rows()}));
    show(&workspace, &mut visual, on_a.clone());
    click(&mut visual, "rail-live-tasks");
    click(&mut visual, "task-row-sh1");
    assert!(visual.debug_bounds("tasks-panel").is_some());

    // An agent row opens its own chat under the same session: that is not
    // a switch, so the panel stays.
    let mut child = on_a.clone();
    child.sessions.child = Some(wks_native::controller::ChildTarget {
        parent: "a".into(),
        agent: "ag1".into(),
    });
    show(&workspace, &mut visual, child);
    assert!(workspace.read_with(&visual, |this, _| this.tasks.open));

    let mut on_b = on_a.clone();
    on_b.sessions.selected = Some("b".into());
    show(&workspace, &mut visual, on_b);
    // (Debug bounds outlive the element they measured, so the panel's
    // absence is read from the workspace, not the frame.)
    let (open, showing, log) = workspace.read_with(&visual, |this, _| {
        (
            this.tasks.open,
            this.tasks_showing(),
            this.tasks.log.clone(),
        )
    });
    assert!(!open && !showing, "a's tasks never follow the user to b");
    assert!(log.is_none());
    drain(&mut commands);
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(3));
    visual.run_until_parked();
    assert_eq!(
        log_request(&drain(&mut commands)),
        None,
        "no more log reads"
    );

    // Coming back finds it closed too: the chip opens it again.
    show(&workspace, &mut visual, on_a);
    assert!(!workspace.read_with(&visual, |this, _| this.tasks_showing()));
    click(&mut visual, "rail-live-tasks");
    assert!(workspace.read_with(&visual, |this, _| this.tasks_showing()));
}
