//! The Jobs page: a view of the hub's jobs whose only writes are the owner's
//! approve, pause/resume, run and remove.
use super::*;
use wks_native::fleet::requests::JobAction;
use wks_native::requests::ContextRequest;
use wks_native::requests::FleetRequest;

fn listed() -> serde_json::Value {
    serde_json::json!({"jobs":[
        {"id":"job","name":"Prune","enabled":true,"trigger":{"kind":"interval","everyMinutes":240},
         "action":{"kind":"shell","shell":{"command":"git worktree prune"}},
         "lastRun":{"startedAt":1,"finishedAt":2,"status":"ok"}},
        {"id":"change","name":"Prune","enabled":false,"proposedBy":"helper","replaces":"job",
         "trigger":{"kind":"daily","at":"03:00"},
         "action":{"kind":"shell","shell":{"command":"git worktree prune"}}}
    ]})
}

#[gpui::test]
fn jobs_page_reviews_a_proposed_change_and_only_writes_owner_actions(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    // Tall enough that the open proposal's details (Host row included)
    // leave the next row's actions on screen.
    visual.simulate_resize(size(px(1000.), px(900.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.open_feature(Screen::Jobs, window, cx);
        })
    });
    visual.run_until_parked();
    assert!(
        effects(&mut commands).iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Fleet(FleetRequest::Jobs))
        )),
        "opening the page reads the jobs"
    );
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::Jobs),
        1,
        listed(),
    );

    // The proposal sorts first and opens to the job it would change.
    click(&mut visual, "job-row-0");
    assert!(visual.debug_bounds("job-detail").is_some());
    assert!(effects(&mut commands).iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Fleet(FleetRequest::JobHistory { id })) if id == "change"
    )));
    click(&mut visual, "job-approve-0");
    let approval = effects(&mut commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Request(ContextRequest::Fleet(FleetRequest::JobAction(JobAction::Save(
                spec,
            )))) => Some(spec),
            _ => None,
        })
        .expect("approve saves the proposal");
    assert_eq!(approval["id"], "change");
    assert_eq!(approval["replaces"], "job");
    assert_eq!(approval["enabled"], true);
    assert!(approval.get("proposedBy").is_none());

    // Removing a job takes a second click; nothing is sent on the first.
    click(&mut visual, "job-remove-1");
    assert!(!effects(&mut commands).iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Fleet(FleetRequest::JobAction(_)))
    )));
    click(&mut visual, "job-remove-1");
    assert!(effects(&mut commands).iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Fleet(FleetRequest::JobAction(JobAction::Remove(id)))) if id == "job"
    )));

    // A write answers with the refreshed list, which the page then shows.
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::JobAction(JobAction::Remove("job".into()))),
        2,
        serde_json::json!({"jobs":[]}),
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.job_rows(), Some(vec![]));
    });
}

/// The card says what the job's sessions may do, in words, and the user picks
/// it before approving.
#[gpui::test]
fn a_proposal_is_approved_with_the_access_the_user_picks(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(900.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.open_feature(Screen::Jobs, window, cx);
        })
    });
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::Jobs),
        1,
        serde_json::json!({"jobs":[
            {"id":"nightly","name":"Nightly","enabled":false,"proposedBy":"helper",
             "trigger":{"kind":"daily","at":"03:00"},
             "access":{"mode":"default","source":"job"},
             "action":{"kind":"spawn","spawn":{"provider":"claude","cwd":"/w","message":"Tidy"}}}
        ]}),
    );
    assert!(visual.debug_bounds("job-access-0").is_some());
    workspace.read_with(&visual, |this, _| {
        let words = this.job_rows().unwrap()[0].access.words();
        assert!(words.contains("will wait for you"), "{words}");
    });
    effects(&mut commands);
    // Ask, Accept edits, …
    click(&mut visual, "job-access-choice-1");
    assert!(
        effects(&mut commands).is_empty(),
        "nothing is sent until it is approved"
    );
    click(&mut visual, "job-worktree-switch-0");
    assert!(effects(&mut commands).is_empty());
    click(&mut visual, "job-approve-0");
    let approved = effects(&mut commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Request(ContextRequest::Fleet(FleetRequest::JobAction(JobAction::Save(
                spec,
            )))) => Some(spec),
            _ => None,
        })
        .expect("approve saves the proposal");
    assert_eq!(approved["action"]["spawn"]["permissionMode"], "acceptEdits");
    assert_eq!(approved["action"]["spawn"]["worktree"], true);

    // On an approved job, the switch in its details saves at once.
    let mut job = approved.clone();
    job["access"] = serde_json::json!({"mode":"acceptEdits","source":"job"});
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::JobAction(JobAction::Save(approved.clone()))),
        2,
        serde_json::json!({"jobs":[job]}),
    );
    // Bounds outlive what was drawn there; only the coming frames count.
    visual.update(|window, cx| {
        window.clear_debug_bounds();
        workspace.update(cx, |_, cx| cx.notify());
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("job-worktree-0").is_none());
    workspace.update(&mut visual, |this, cx| {
        this.extras.job_expanded = Some("nightly".into());
        cx.notify();
    });
    visual.run_until_parked();
    click(&mut visual, "job-worktree-switch-0");
    let saved = effects(&mut commands)
        .into_iter()
        .find_map(|c| match c {
            Command::Request(ContextRequest::Fleet(FleetRequest::JobAction(JobAction::Save(
                spec,
            )))) => Some(spec),
            _ => None,
        })
        .expect("the switch saves the job");
    assert_eq!(saved["action"]["spawn"]["worktree"], false);
    assert_eq!(saved["enabled"], true);
    assert!(saved.get("access").is_none(), "live fields stay out");
}

#[gpui::test]
fn runs_tab_lists_every_jobs_runs_and_opens_one_to_its_output(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.open_feature(Screen::Jobs, window, cx);
        })
    });
    visual.run_until_parked();
    assert!(
        effects(&mut commands).iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Fleet(FleetRequest::JobRuns))
        )),
        "opening the page reads every job's runs"
    );
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::Jobs),
        1,
        listed(),
    );
    let now = wks_native::conversation::timing::now_ms();
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::JobRuns),
        2,
        serde_json::json!({"runs":[
            {"jobId":"job","startedAt":now - 60_000,"finishedAt":now - 55_000,
             "status":"error","detail":"shell exited nonzero — output: fatal: not a git repository"},
            {"jobId":"gone","startedAt":now - 120_000,"finishedAt":now - 119_000,"status":"ok"},
            {"jobId":"job","startedAt":now - 86_400_000,"finishedAt":now - 86_399_000,"status":"ok"}
        ]}),
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.job_runs().map(|r| r.len()), Some(3));
    });

    click(&mut visual, "jobs-tab-runs");
    assert!(
        effects(&mut commands).iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Fleet(FleetRequest::JobRuns))
        )),
        "the Runs tab reads the runs again"
    );
    workspace.read_with(&visual, |this, _| assert!(this.extras.job_runs_tab));

    // A run opens to its whole output.
    click(&mut visual, "job-run-0");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.job_run_open,
            Some(("job".to_owned(), now - 60_000))
        );
    });
    assert!(visual.debug_bounds("job-run-detail-0").is_some());

    click(&mut visual, "job-runs-failed");
    workspace.read_with(&visual, |this, _| assert!(this.extras.job_failed_only));

    // Show job returns to the job, opened on its own history.
    click(&mut visual, "job-run-job-0");
    workspace.read_with(&visual, |this, _| {
        assert!(!this.extras.job_runs_tab);
        assert_eq!(this.extras.job_expanded.as_deref(), Some("job"));
    });
    assert!(effects(&mut commands).iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Fleet(FleetRequest::JobHistory { id })) if id == "job"
    )));

    // A hub that cannot list every job's runs leaves the page usable.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(wks_native::requests::RequestState {
                request: FleetRequest::JobRuns.into(),
                number: 3,
                loading: false,
                error: Some("jobs.history requires {id}".into()),
                value: Arc::new(serde_json::Value::Null),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    click(&mut visual, "jobs-tab-runs");
    workspace.read_with(&visual, |this, _| assert_eq!(this.job_runs(), None));
}

/// A session a job started says so in the sidebar, and its run in the Runs
/// tab names it and opens it directly.
#[gpui::test]
fn job_sessions_are_marked_and_open_from_their_run(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = state("b");
    let mut sessions = (*view.sessions.roster).clone();
    sessions[0].job_id = Some("job".into());
    view.sessions.roster = Arc::new(sessions);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(view), window, cx);
            this.open_feature(Screen::Jobs, window, cx);
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("sidebar-job-0").is_some(), "job chip");
    assert!(visual.debug_bounds("sidebar-job-1").is_none());
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::Jobs),
        1,
        listed(),
    );
    let now = wks_native::conversation::timing::now_ms();
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::JobRuns),
        2,
        serde_json::json!({"runs":[
            {"jobId":"job","startedAt":now - 60_000,"finishedAt":now - 55_000,
             "status":"ok","detail":"spawned a"},
            {"jobId":"job","startedAt":now - 120_000,"finishedAt":now - 119_000,
             "status":"ok","detail":"spawned gone"}
        ]}),
    );
    click(&mut visual, "jobs-tab-runs");
    // An archived session is no longer listed, and opens all the same.
    click(&mut visual, "job-run-row-session-1");
    assert!(
        effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::OpenRecent(s) if s.id == "gone")),
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_feature(Screen::Jobs, window, cx);
        })
    });
    visual.run_until_parked();
    effects(&mut commands);
    click(&mut visual, "job-run-row-session-0");
    assert!(
        effects(&mut commands)
            .iter()
            .any(|c| matches!(c, Command::Select(id) if id == "a")),
        "Open selects the job's session"
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::Conversation);
        // The row's own toggle did not also fire.
        assert_eq!(this.extras.job_run_open, None);
    });
}

/// A run lasts as long as its session works: it leads the list as Running or
/// Needs approval, and ends with what the agent said.
#[gpui::test]
fn a_run_is_open_until_its_agent_is_done(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(900.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.open_feature(Screen::Jobs, window, cx);
        })
    });
    let now = wks_native::conversation::timing::now_ms();
    let mut jobs = listed();
    jobs["jobs"][0]["running"] = true.into();
    jobs["jobs"][0]["run"] = serde_json::json!({"jobId": jobs["jobs"][0]["id"],
        "startedAt": now - 1_000, "status": "waiting", "waits": "approval", "sessionId": "a"});
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::Jobs),
        1,
        jobs,
    );
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::JobRuns),
        2,
        serde_json::json!({"runs":[
            {"jobId":"job","startedAt":now - 60_000,"finishedAt":now - 55_000,
             "status":"ok","detail":"All tidy.","sessionId":"a"},
        ]}),
    );
    workspace.read_with(&visual, |this, _| {
        let runs = this.job_runs().unwrap();
        assert_eq!(runs.len(), 2);
        assert!(runs[0].waiting() && runs[0].open());
        assert_eq!(runs[0].spawned(), Some("a"));
        assert_eq!(
            (runs[1].spawned(), runs[1].summary()),
            (Some("a"), "All tidy.")
        );
        // Never sent back with the job.
        let job = &this.job_rows().unwrap()[0];
        assert!(job.with_enabled(false).get("run").is_none());
    });
}

/// A hub that cannot list jobs gets a plain explanation and a retry, not a
/// bare error as the page's first line.
#[gpui::test]
fn jobs_that_cannot_load_explain_and_retry(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(state("a")), window, cx);
            this.open_feature(Screen::Jobs, window, cx);
            let mut view = (*this.view).clone();
            view.put_request(wks_native::requests::RequestState {
                request: FleetRequest::Jobs.into(),
                number: 1,
                loading: false,
                error: Some("Unknown method: jobs.list".into()),
                value: Arc::new(serde_json::Value::Null),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("jobs-unavailable").is_some());
    effects(&mut commands);
    click(&mut visual, "jobs-retry");
    assert!(
        effects(&mut commands).iter().any(|c| matches!(
            c,
            Command::Request(ContextRequest::Fleet(FleetRequest::Jobs))
        )),
        "Try again reads the jobs again"
    );
    // Once the hub lists them, the rows show. (Test frames keep every
    // selector ever drawn, so the explanation's absence is not checkable.)
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::Jobs),
        2,
        listed(),
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.job_rows().map(|rows| rows.len()), Some(2))
    });
    assert!(visual.debug_bounds("job-row-0").is_some());
}

#[gpui::test]
fn the_workspace_menu_counts_jobs_waiting_for_approval(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let open_menu = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.nav_menu = Some(gpui::point(px(20.), px(600.)));
                cx.notify();
            })
        });
        visual.run_until_parked();
    };
    open_menu(&mut visual);
    assert!(visual.debug_bounds("nav-jobs").is_some());
    assert!(visual.debug_bounds("nav-jobs-waiting").is_none());
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::Jobs),
        1,
        listed(),
    );
    open_menu(&mut visual);
    assert!(visual.debug_bounds("nav-jobs-waiting").is_some());
    workspace.read_with(&visual, |this, _| assert_eq!(this.jobs_waiting(), 1));
}

#[gpui::test]
fn the_jobs_page_says_what_closing_the_window_does(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_feature(Screen::Jobs, window, cx))
    });
    visual.run_until_parked();
    // Another machine's hub: closing this window changes nothing there.
    assert!(visual.debug_bounds("jobs-keep-running").is_none());
    let says =
        |visual: &VisualTestContext| workspace.read_with(visual, |this, _| this.jobs_description());
    assert!(says(&visual).contains("even while this window is closed"));
    let kept = std::rc::Rc::new(std::cell::Cell::new(false));
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.configure_local(true, kept.clone());
            cx.notify();
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("jobs-keep-running").is_some());
    assert!(says(&visual).contains("Closing this window stops jobs"));
    visual.update(|_, cx| workspace.update(cx, |this, cx| this.set_keep_running(true, cx)));
    assert!(kept.get(), "what the close button reads");
    assert!(says(&visual).contains("keep running"));
}

#[gpui::test]
fn a_job_the_hub_can_no_longer_run_says_why_and_pauses_without_the_live_fields(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(900.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_feature(Screen::Jobs, window, cx))
    });
    let mut rows = listed();
    rows["jobs"][0]["problems"] = serde_json::json!(["it calls old.method, which is gone"]);
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Fleet(FleetRequest::Jobs),
        1,
        rows,
    );
    assert!(visual.debug_bounds("job-problem-1").is_some());
    assert!(visual.debug_bounds("job-problem-0").is_none());
    workspace.read_with(&visual, |this, _| {
        let rows = this.job_rows().unwrap();
        assert!(rows[1].with_enabled(false).get("problems").is_none());
    });
}
