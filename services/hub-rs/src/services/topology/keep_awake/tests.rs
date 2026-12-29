use super::*;
use serde_json::json;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

const NOW: i64 = 1_800_000_000_000;

fn works(row: Value) -> bool {
    Watch::default().works(
        &Sample {
            sessions: vec![row],
            busy: false,
        },
        NOW,
    )
}

#[test]
fn only_real_work_counts() {
    let task = |more: Value| {
        let mut task = json!({"id":"t","taskType":"local_bash","status":"running","startedAt":NOW});
        task.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        json!({"session_id":"s","mode":"input","background_tasks":1,"background_task_list":[task]})
    };
    let hours = |h: i64| NOW - h * 60 * 60_000;
    let with = |mut row: Value, key: &str, value: Value| {
        row[key] = value;
        row
    };
    let said = |h: i64| {
        let at = chrono::DateTime::from_timestamp_millis(hours(h)).unwrap();
        json!(at.to_rfc3339())
    };
    let responding = json!({"session_id":"s","mode":"responding"});
    let card = json!({"kind":"approval","toolName":"Bash"});
    let subagent = json!([{"id":"a","status":"running"}]);
    let cases = [
        ("a turn", responding.clone(), true),
        (
            "at its prompt",
            json!({"session_id":"s","mode":"input"}),
            false,
        ),
        (
            "not started, or a terminal",
            json!({"session_id":"s","mode":"unknown"}),
            false,
        ),
        (
            "over",
            json!({"session_id":"s","mode":"stopped","background_tasks":1}),
            false,
        ),
        (
            "asks to run a tool",
            json!({"session_id":"s","mode":"approval"}),
            false,
        ),
        (
            "asks a question",
            json!({"session_id":"s","mode":"question"}),
            false,
        ),
        (
            "a turn held by a card",
            with(responding.clone(), "pending", card.clone()),
            false,
        ),
        (
            "a turn quiet for ten minutes",
            with(responding.clone(), "quiet_since", json!(NOW - 10 * 60_000)),
            true,
        ),
        (
            "a stuck turn",
            with(responding.clone(), "quiet_since", json!(hours(1))),
            false,
        ),
        (
            "a long build",
            with(responding.clone(), "updated_at", said(3)),
            true,
        ),
        (
            "a command that hangs",
            with(responding.clone(), "updated_at", said(5)),
            false,
        ),
        (
            "a turn that rests for a minute",
            with(responding.clone(), "resting_until", json!(NOW + 60_000)),
            true,
        ),
        (
            "a turn that rests for hours",
            with(responding.clone(), "resting_until", json!(hours(-3))),
            false,
        ),
        (
            "a subagent after the turn",
            json!({"session_id":"s","mode":"input","subagents":subagent}),
            true,
        ),
        (
            "a subagent that asks",
            json!({"session_id":"s","mode":"approval","subagents":subagent,"pending":card}),
            false,
        ),
        ("a background command", task(json!({})), true),
        (
            "one while a card waits",
            with(task(json!({})), "pending", card.clone()),
            true,
        ),
        (
            "a workflow while a card waits",
            with(task(json!({"taskType":"local_workflow"})), "pending", card),
            false,
        ),
        ("a finished one", task(json!({"status":"completed"})), false),
        (
            "a forgotten dev server",
            task(json!({"startedAt":hours(5)})),
            false,
        ),
        (
            "one that only watches",
            task(json!({"ambient":true})),
            false,
        ),
    ];
    for (what, row, expected) in cases {
        assert_eq!(works(row), expected, "{what}");
    }
    let mut busy = Sample::default();
    assert!(!Watch::default().works(&busy, NOW));
    busy.busy = true;
    assert!(Watch::default().works(&busy, NOW), "a job's command");
}

#[test]
fn a_queued_script_counts_while_it_runs() {
    let item = |kind: &str, state: &str| Item {
        kind: kind.into(),
        state: state.into(),
        ..Item::default()
    };
    assert!(script_runs(&[
        item("spawn", RUNNING),
        item("shell", RUNNING)
    ]));
    // An agent's session tells of it; a script that waits does nothing.
    assert!(!script_runs(&[
        item("spawn", RUNNING),
        item("shell", "queued")
    ]));
}

#[test]
fn a_task_no_provider_dates_counts_from_when_it_was_seen() {
    let mut watch = Watch::default();
    let sample = |tasks: u64| Sample {
        sessions: vec![json!({"session_id":"s","mode":"input","background_tasks":tasks})],
        busy: false,
    };
    assert!(watch.works(&sample(1), NOW));
    assert!(watch.works(&sample(1), NOW + TASK_MAX_MS - 1));
    assert!(!watch.works(&sample(1), NOW + TASK_MAX_MS));
    assert!(!watch.works(&sample(0), NOW + TASK_MAX_MS));
    assert!(watch.works(&sample(1), NOW + TASK_MAX_MS), "a new one");
}

#[derive(Clone, Default)]
struct Fake {
    held: Arc<AtomicUsize>,
    asked: Arc<AtomicUsize>,
    refuse: Arc<AtomicBool>,
    gone: Arc<AtomicBool>,
}
struct FakeHold(Fake);
impl Power for Fake {
    type Hold = FakeHold;
    fn hold(&mut self) -> anyhow::Result<FakeHold> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        anyhow::ensure!(!self.refuse.load(Ordering::SeqCst), "refused");
        self.held.fetch_add(1, Ordering::SeqCst);
        Ok(FakeHold(self.clone()))
    }
}
impl Hold for FakeHold {
    fn check(&mut self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.0.gone.load(Ordering::SeqCst), "gone");
        Ok(())
    }
}
impl Drop for FakeHold {
    fn drop(&mut self) {
        self.0.held.fetch_sub(1, Ordering::SeqCst);
    }
}

#[tokio::test(start_paused = true)]
async fn it_holds_while_work_goes_on_and_lets_go_a_minute_after() {
    let fake = Fake::default();
    let on = Arc::new(AtomicBool::new(false));
    // What the sessions are at: working, idle, or not to be read.
    let mode = Arc::new(Mutex::new(Some("responding")));
    let reads = Arc::new(AtomicUsize::new(0));
    let task = {
        let (fake, on, mode, reads) = (fake.clone(), on.clone(), mode.clone(), reads.clone());
        tokio::spawn(run(
            fake,
            move || on.load(Ordering::SeqCst),
            Arc::new(move || {
                reads.fetch_add(1, Ordering::SeqCst);
                let mode = *mode.lock().unwrap();
                async move {
                    Some(Sample {
                        sessions: vec![json!({"session_id":"s","mode":mode?})],
                        busy: false,
                    })
                }
            }),
        ))
    };
    let pass = async |seconds: u64| tokio::time::sleep(Duration::from_secs(seconds)).await;
    let held = || fake.held.load(Ordering::SeqCst);

    pass(25).await;
    assert_eq!((held(), reads.load(Ordering::SeqCst)), (0, 0), "off");
    on.store(true, Ordering::SeqCst);
    pass(15).await;
    assert_eq!(held(), 1);
    pass(600).await;
    assert_eq!(
        (held(), fake.asked.load(Ordering::SeqCst)),
        (1, 1),
        "one lock"
    );

    *mode.lock().unwrap() = Some("input");
    pass(45).await;
    assert_eq!(held(), 1, "not yet a minute");
    pass(35).await;
    assert_eq!(held(), 0);

    // An engine that does not answer is no work, and no reason to let go early.
    *mode.lock().unwrap() = Some("responding");
    pass(15).await;
    *mode.lock().unwrap() = None;
    pass(30).await;
    assert_eq!(held(), 1);
    pass(50).await;
    assert_eq!(held(), 0);

    // Switched off, it lets go at once.
    *mode.lock().unwrap() = Some("responding");
    pass(15).await;
    assert_eq!(held(), 1);
    on.store(false, Ordering::SeqCst);
    pass(15).await;
    assert_eq!(held(), 0);

    // A lock that cannot be had, or that ends, is not asked for every time.
    on.store(true, Ordering::SeqCst);
    fake.refuse.store(true, Ordering::SeqCst);
    let before = fake.asked.load(Ordering::SeqCst);
    pass(300).await;
    assert_eq!(fake.asked.load(Ordering::SeqCst), before + 1);
    fake.refuse.store(false, Ordering::SeqCst);
    pass(400).await;
    assert_eq!(held(), 1);
    fake.gone.store(true, Ordering::SeqCst);
    pass(15).await;
    assert_eq!(held(), 0);

    fake.gone.store(false, Ordering::SeqCst);
    pass(700).await;
    assert_eq!(held(), 1);
    KeepAwake(task).close().await;
    assert_eq!(held(), 0, "the hub stopped");
}

#[test]
fn it_is_off_until_switched_on() {
    for (value, on) in [
        (json!(null), false),
        (json!(true), true),
        (json!("true"), false),
        (json!(1), false),
    ] {
        assert_eq!(enabled(&json!({"agents":{"keepAwake":value}})), on);
    }
    assert!(!enabled(&json!({"server":{"keepAwakeWhileWaiting":true}})));
}
