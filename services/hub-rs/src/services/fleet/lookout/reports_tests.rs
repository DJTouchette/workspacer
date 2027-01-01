//! What the agents the Lookout started report to it: through the real wakes
//! and progress services, with the rows, conversations and sends faked.
use super::*;
use crate::services::fleet::{
    lookout::reports::{MARK, Reports},
    progress::{Deliver, Progress, UncertainDelivery},
    task_store::OwnerLookup,
    wakes::Wakes,
};

type Fail = Arc<Mutex<Option<fn() -> anyhow::Error>>>;
type Sent = Arc<Mutex<Vec<(String, String)>>>;
type Fleet = Arc<Mutex<BTreeMap<String, Value>>>;

struct Desk {
    juno: Juno,
    rows: Fleet,
    replies: Arc<Mutex<BTreeMap<String, String>>>,
    /// What reached the Lookout, and to which conversation.
    sent: Sent,
    /// What any other parent was told.
    others: Sent,
    /// The error the next sends to the Lookout end in.
    fail: Fail,
    reports: Arc<Reports>,
    wakes: Arc<Wakes>,
    progress: Progress,
    now: std::cell::Cell<i64>,
}

fn agent(id: &str, state: &str) -> Value {
    json!({"sessionId": id, "label": id, "cwd": "/work/app", "status": "active",
        "ambientState": state, "lastActivity": 1, "user_prompts": 1})
}

impl Desk {
    async fn new() -> Self {
        let juno = juno(json!({}));
        juno.open(false).await;
        Self::with(juno, Fleet::default(), None)
    }
    /// A hub over `rows` that keeps its ledgers in `directory`.
    fn with(juno: Juno, rows: Fleet, directory: Option<&std::path::Path>) -> Self {
        let sent = Sent::default();
        let others = Sent::default();
        let fail = Fail::default();
        let replies: Arc<Mutex<BTreeMap<String, String>>> = Arc::default();
        rows.lock()
            .unwrap()
            .entry(juno.current())
            .or_insert_with(|| agent(&juno.current(), "idle"));
        let lookup: OwnerLookup = {
            let rows = rows.clone();
            Arc::new(move |id| rows.lock().unwrap().get(id).cloned())
        };
        let deliver: Deliver = {
            let (sent, fail) = (sent.clone(), fail.clone());
            Arc::new(move |id, text| {
                let failed = *fail.lock().unwrap();
                sent.lock().unwrap().push((id, text));
                Box::pin(async move { failed.map_or(Ok(()), |error| Err(error())) })
            })
        };
        let reports = Reports::open(directory.map(|directory| directory.to_path_buf()));
        juno.lookout.attach_reports(reports.clone());
        reports.attach(Arc::downgrade(&juno.lookout), lookup.clone(), deliver);
        let told = others.clone();
        let mut wakes = {
            let (rows, replies) = (rows.clone(), replies.clone());
            Wakes::new(
                lookup.clone(),
                Arc::new(move || rows.lock().unwrap().values().cloned().collect()),
                Arc::new(move |id| {
                    let reply = replies.lock().unwrap().get(&id).cloned();
                    Box::pin(async move {
                        Ok(json!({"items": [{"kind": "user_message", "text": "task"},
                            {"kind": "assistant_text", "text": reply.unwrap_or_default()}]}))
                    })
                }),
                Arc::new(move |id, text, _| {
                    told.lock().unwrap().push((id, text));
                    Box::pin(async { Ok(()) })
                }),
                None,
                None,
            )
        };
        if let Some(directory) = directory {
            wakes.persist(directory.join("child-finishes.json"));
        }
        wakes.report_to(reports.clone());
        let progress = Progress::new(lookup, Arc::new(|_, _| panic!("told as a parent")))
            .with_reports(reports.clone());
        wakes.prime(&rows.lock().unwrap().values().cloned().collect::<Vec<_>>());
        Self {
            juno,
            rows,
            replies,
            sent,
            others,
            fail,
            reports,
            wakes,
            progress,
            now: std::cell::Cell::new(now_ms()),
        }
    }
    /// An agent the Lookout started, working on its first message.
    fn start(&self, id: &str) {
        let mut row = agent(id, "streaming");
        row[MARK] = json!(true);
        self.see(row);
    }
    fn see(&self, row: Value) {
        let id = row["sessionId"].as_str().unwrap().to_owned();
        self.rows.lock().unwrap().insert(id, row.clone());
        self.wakes.observe(&row, self.now.get());
    }
    fn change(&self, id: &str, change: impl FnOnce(&mut Value)) {
        let mut row = self.rows.lock().unwrap()[id].clone();
        row["lastActivity"] = json!(row["lastActivity"].as_i64().unwrap() + 1);
        change(&mut row);
        self.see(row);
    }
    fn state(&self, id: &str, state: &str) {
        self.change(id, |row| row["ambientState"] = json!(state));
    }
    fn finish(&self, id: &str, reply: &str) {
        self.replies.lock().unwrap().insert(id.into(), reply.into());
        self.state(id, "idle");
    }
    /// `ms` pass: what is due is told.
    async fn pass(&self, ms: i64) {
        self.now.set(self.now.get() + ms);
        self.wakes.tick(self.now.get()).await.unwrap();
        self.now.set(self.now.get() + 2_500);
        for _ in 0..3 {
            self.reports.clone().step(self.now.get()).await;
        }
    }
    /// What the Lookout was told since the last call, a text per message.
    fn told(&self) -> Vec<String> {
        let sent = std::mem::take(&mut *self.sent.lock().unwrap());
        sent.into_iter().map(|(_, text)| text).collect()
    }
}

/// What the hub kept comes with the user's next message, so a report before
/// that says that there is something to look up.
#[tokio::test]
async fn a_report_that_opens_a_fresh_conversation_says_so() {
    let desk = Desk::new().await;
    desk.juno.say("count the words");
    for fresh in [false, true] {
        if fresh {
            desk.juno.reset().await;
            let id = desk.juno.current();
            desk.see(agent(&id, "idle"));
        }
        desk.start("counter");
        desk.finish("counter", if fresh { "two" } else { "one" });
        desk.pass(2_000).await;
        let told = desk.told().join("\n");
        assert!(told.contains("last reply: "), "{told}");
        assert_eq!(told.contains("This is a fresh conversation"), fresh);
    }
}

#[tokio::test]
async fn an_agent_it_started_reports_every_time_it_finishes() {
    let desk = Desk::new().await;
    desk.start("parser");
    desk.finish("parser", "The parser is rewritten.");
    desk.pass(2_000).await;
    let told = desk.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].starts_with(
            "[fleet] Reports from agents you started:\n- parser (session:parser, cwd /work/app) — last reply: The parser is rewritten.\n"
        ),
        "{}",
        told[0]
    );
    // Nothing more until it works again, for the Lookout or for the user.
    desk.pass(600_000).await;
    assert!(desk.told().is_empty());
    desk.state("parser", "thinking");
    desk.finish("parser", "The tests are in too.");
    desk.pass(2_000).await;
    assert!(desk.told()[0].contains("The tests are in too."));
    assert!(desk.others.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_session_with_agents_at_work_has_not_finished_and_theirs_are_not_told() {
    let desk = Desk::new().await;
    desk.start("lead");
    let mut helper = agent("helper", "streaming");
    helper["parentSessionId"] = json!("lead");
    desk.see(helper);
    desk.finish("lead", "I started a helper and wait for it.");
    desk.pass(2_000).await;
    desk.pass(60_000).await;
    assert!(desk.told().is_empty(), "its own agent still works");
    // The helper tells its own parent, which goes on and then is done.
    desk.finish("helper", "helped");
    desk.pass(2_000).await;
    assert_eq!(desk.others.lock().unwrap()[0].0, "lead");
    assert!(desk.told().is_empty(), "never of the agent further down");
    desk.state("lead", "thinking");
    desk.finish("lead", "All of it is done.");
    desk.pass(10_000).await;
    let told = desk.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("All of it is done.") && !told[0].contains("helper"));
}

/// Its agents may never be done: one left a server running, or waits on
/// somebody. And what it cannot go on without does not wait for them.
#[tokio::test]
async fn a_finish_does_not_wait_for_ever_and_an_escalation_not_at_all() {
    let desk = Desk::new().await;
    desk.start("lead");
    let mut helper = agent("helper", "background");
    helper["parentSessionId"] = json!("lead");
    desk.see(helper);
    desk.finish("lead", "Done, and the server runs.");
    desk.pass(2_000).await;
    assert!(desk.told().is_empty());
    desk.wakes.still_since("lead", 6 * 60_000);
    desk.pass(6_000).await;
    let told = desk.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("Done, and the server runs."));
    desk.state("helper", "streaming");
    desk.state("lead", "thinking");
    desk.finish(
        "lead",
        "```wks-escalation\n{\"type\":\"worker-escalation\",\"status\":\"blocked\",\"reason\":\"Which port?\",\"requiredAuthorityOrDecision\":\"a port\",\"changed\":false,\"nextAction\":\"wait\"}\n```",
    );
    desk.pass(2_000).await;
    let told = desk.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("Which port?"));
}

#[tokio::test]
async fn work_moved_to_another_provider_was_not_cancelled() {
    let desk = Desk::new().await;
    desk.start("old");
    desk.reports
        .note(&desk.rows.lock().unwrap()["old"], "halfway", false);
    desk.wakes.stopping("old", true);
    let mut new = agent("new", "streaming");
    (new[MARK], new["provider"]) = (json!(true), json!("codex"));
    desk.see(new.clone());
    desk.wakes.continued("old", &new);
    desk.pass(2_000).await;
    let told = desk.told().join("\n");
    assert!(!told.contains("stopped by the user"), "{told}");
    assert!(told.contains("session:old is over") && told.contains("(session:new"));
    assert!(told.contains("halfway"));
    desk.finish("new", "Moved and done.");
    desk.pass(2_000).await;
    assert!(desk.told()[0].contains("Moved and done."));
}

#[tokio::test]
async fn messages_it_has_no_time_for_are_refused_and_never_dropped() {
    let desk = Desk::new().await;
    desk.start("busy");
    desk.state(&desk.juno.current(), "thinking");
    let row = desk.rows.lock().unwrap()["busy"].clone();
    let write = |text: &str| desk.juno.lookout.agent_message(&row, text);
    for n in 0..10 {
        write(&format!("message {n}.")).unwrap();
    }
    let error = write("message 10.").unwrap_err().to_string();
    assert!(error.contains("Nothing was sent"), "{error}");
    // Nor does its progress push one out.
    desk.reports.note(&row, "half done", false);
    desk.state(&desk.juno.current(), "idle");
    desk.pass(2_000).await;
    let told = desk.told().join("\n");
    assert!(told.contains("message 0.") && told.contains("message 9."));
    write("message 10.").unwrap();
}

/// The hub closes while a report is on its way: it is waited for, so the next
/// run does not tell it again.
#[tokio::test]
async fn a_report_on_its_way_when_the_hub_closes_is_not_told_again() {
    let juno = juno(json!({}));
    juno.open(false).await;
    let reports = Reports::open(None);
    juno.lookout.attach_reports(reports.clone());
    let row = agent(&juno.current(), "idle");
    let (sending, sent) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(Mutex::new(0)),
    );
    let (started, arrived) = (sending.clone(), sent.clone());
    reports.attach(
        Arc::downgrade(&juno.lookout),
        Arc::new(move |_| Some(row.clone())),
        Arc::new(move |_, _| {
            let (started, arrived) = (started.clone(), arrived.clone());
            Box::pin(async move {
                started.notify_one();
                tokio::time::sleep(Duration::from_millis(100)).await;
                *arrived.lock().unwrap() += 1;
                Ok(())
            })
        }),
    );
    reports.note(&json!({"sessionId": "a"}), "hi", false);
    let run = tokio::spawn(reports.clone().run());
    sending.notified().await;
    reports.close();
    run.await.unwrap();
    assert_eq!(*sent.lock().unwrap(), 1);
    assert_eq!(reports.step(now_ms() + 60_000).await, None);
}

#[tokio::test]
async fn reports_that_land_together_go_in_one_message_when_it_is_free() {
    let desk = Desk::new().await;
    let juno = desk.juno.current();
    desk.state(&juno, "thinking");
    for id in ["one", "two", "three"] {
        desk.start(id);
    }
    desk.finish("one", "first");
    desk.pass(2_000).await;
    desk.finish("two", "second");
    let note = json!({"callerSessionId": "three", "note": "halfway"});
    let answer = desk.progress.report(note, 0).await.unwrap();
    assert_eq!(answer["deliveredTo"], "assistant");
    desk.pass(2_000).await;
    assert!(desk.told().is_empty(), "it is in the middle of its turn");
    desk.state(&juno, "idle");
    desk.pass(2_000).await;
    let told = desk.told();
    assert_eq!(told.len(), 1, "{told:?}");
    for said in [
        "last reply: first",
        "last reply: second",
        "reports: halfway",
    ] {
        assert!(told[0].contains(said), "{said}: {}", told[0]);
    }
    // While the user is being asked something, it waits however long; in a
    // turn that does not end, not for ever.
    desk.start("four");
    desk.finish("four", "fourth");
    desk.state(&juno, "waiting_approval");
    desk.pass(3_600_000).await;
    assert!(desk.told().is_empty());
    desk.state(&juno, "streaming");
    desk.pass(2_000).await;
    assert_eq!(desk.told().len(), 1);
}

#[tokio::test]
async fn a_blocked_agent_is_told_with_what_it_asks_unless_settled_meanwhile() {
    let desk = Desk::new().await;
    desk.start("deploy");
    let ask = |row: &mut Value| {
        row["ambientState"] = json!("waiting_approval");
        row["pendingApproval"] =
            json!({"toolName": "Bash", "toolInput": {"command": "make\ndeploy"}});
    };
    desk.change("deploy", ask);
    // One the user answers right away is no news.
    desk.pass(5_000).await;
    assert!(desk.told().is_empty());
    desk.now.set(desk.now.get() + 20_000);
    desk.pass(1_000).await;
    desk.pass(2_000).await;
    let told = desk.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("(session:deploy, approval) — reports: wants to use Bash: make deploy\n"),
        "{}",
        told[0]
    );
    // Settled while the Lookout was busy: not told.
    let juno = desk.juno.current();
    desk.state(&juno, "thinking");
    desk.state("deploy", "streaming");
    desk.change("deploy", ask);
    desk.pass(21_000).await;
    desk.pass(2_000).await;
    desk.state("deploy", "streaming");
    desk.state(&juno, "idle");
    desk.pass(2_000).await;
    assert!(desk.told().is_empty());
}

#[tokio::test]
async fn a_long_last_message_is_cut_with_where_to_read_the_rest() {
    let desk = Desk::new().await;
    desk.start("writer");
    desk.finish(
        "writer",
        &format!("Done.\n\n{}THE END", "word ".repeat(2_000)),
    );
    desk.pass(2_000).await;
    let told = desk.told().remove(0);
    assert!(told.contains("Full final message — writer (session:writer):\nDone.\n\nword"));
    assert!(told.contains("of 10014 characters; get_conversation with lastMessage:true"));
    assert!(!told.contains("THE END"));
    assert!(told.len() < 3_500, "{}", told.len());
}

#[tokio::test]
async fn reports_wait_out_a_restart_and_reach_the_conversation_it_has_now() {
    let directory = tempfile::tempdir().unwrap();
    let juno = juno(json!({}));
    juno.open(false).await;
    let first = juno.current();
    let desk = Desk::with(juno, Fleet::default(), Some(directory.path()));
    desk.change(&first, |row| row["status"] = json!("ended"));
    desk.start("done");
    desk.start("cut");
    desk.finish("done", "finished before the restart");
    desk.pass(2_000).await;
    assert!(
        desk.told().is_empty(),
        "it is not running: only the user brings it back"
    );
    desk.wakes.save();
    // The hub starts again; the user starts the Lookout's conversation afresh.
    let Desk { juno, rows, .. } = desk;
    {
        let mut rows = rows.lock().unwrap();
        for id in ["done", "cut"] {
            let row = rows.get_mut(id).unwrap();
            (row["status"], row["ambientState"]) = (json!("ended"), json!("idle"));
        }
    }
    juno.reset().await;
    let second = juno.current();
    assert_ne!(first, second);
    // Its reports are attached once a process: a new one here.
    let again = Lookout::open(None, None, Some(juno.config.clone()), None, None);
    again
        .record(Record {
            session_id: second.clone(),
            ..juno.lookout.recorded().unwrap()
        })
        .unwrap();
    let juno = Juno {
        lookout: again,
        ..juno
    };
    let desk = Desk::with(juno, rows, Some(directory.path()));
    desk.pass(11_000).await;
    let sent = std::mem::take(&mut *desk.sent.lock().unwrap());
    let text: String = sent.iter().map(|(_, text)| text.as_str()).collect();
    assert!(sent.iter().all(|(id, _)| *id == second), "{sent:?}");
    assert!(text.contains("finished before the restart"), "{text}");
    assert!(
        text.contains("cut (session:cut, cwd /work/app) — interrupted when the app closed"),
        "{text}"
    );
}

#[tokio::test]
async fn a_refused_report_is_told_later_and_one_that_may_have_arrived_never_twice() {
    let desk = Desk::new().await;
    desk.start("one");
    *desk.fail.lock().unwrap() = Some(|| anyhow!("not running yet"));
    desk.finish("one", "first");
    desk.pass(2_000).await;
    assert_eq!(desk.told().len(), 1);
    *desk.fail.lock().unwrap() = Some(|| UncertainDelivery("timed out".into()).into());
    desk.pass(6_000).await;
    assert_eq!(desk.told().len(), 1, "told again after a refusal");
    *desk.fail.lock().unwrap() = None;
    desk.pass(600_000).await;
    assert!(desk.told().is_empty());
}

#[tokio::test]
async fn work_the_user_stops_is_told_and_work_it_stops_itself_is_not() {
    let desk = Desk::new().await;
    for id in ["mine", "its"] {
        desk.start(id);
    }
    desk.wakes.stopping("mine", true);
    desk.wakes.forget("mine");
    desk.wakes.stopping("its", false);
    desk.wakes.forget("its");
    // Its work was over already: closing it is no news.
    desk.start("over");
    desk.finish("over", "ok");
    desk.pass(2_000).await;
    let told = desk.told().join("\n");
    assert!(told.contains("mine (session:mine, cwd /work/app) — stopped by the user"));
    assert!(!told.contains("session:its"), "{told}");
    desk.wakes.stopping("over", true);
    desk.wakes.forget("over");
    desk.pass(2_000).await;
    assert!(desk.told().is_empty());
}

#[tokio::test]
async fn only_an_agent_it_started_can_write_to_it() {
    let desk = Desk::new().await;
    let write = |row: &Value, text: &str| desk.juno.lookout.agent_message(row, text);
    let mut mine = agent("mine", "streaming");
    mine[MARK] = json!(true);
    write(&mine, "Which of the two\n- databases?").unwrap();
    let error = write(&mine, &"x".repeat(1_501)).unwrap_err().to_string();
    assert!(error.contains("at most 1500"), "{error}");
    let mut deeper = agent("deeper", "streaming");
    deeper["parentSessionId"] = json!("mine");
    let error = write(&deeper, "hello").unwrap_err().to_string();
    assert!(error.contains("your own parent, session mine"), "{error}");
    // Nobody can name the parent the mark stands for.
    let mut forged = agent("forged", "streaming");
    forged["parentSessionId"] = json!("@lookout");
    for other in [agent("users", "streaming"), forged] {
        assert!(write(&other, "hello").is_err());
    }
    desk.pass(0).await;
    let told = desk.told();
    assert_eq!(told.len(), 1);
    assert!(told[0].contains("reports: Which of the two - databases?\n"));
}

#[tokio::test]
async fn nothing_to_tell_runs_no_timer() {
    let desk = Desk::new().await;
    assert_eq!(desk.reports.clone().step(now_ms()).await, None);
    desk.reports.note(&json!({"sessionId": "a"}), "hi", false);
    assert!(desk.reports.clone().step(now_ms()).await.is_some());
    desk.pass(0).await;
    assert_eq!(
        desk.reports.clone().step(desk.now.get() + 60_000).await,
        None
    );
}

/// What an agent on a linked machine reports: saved before the other machine is
/// told so, told once, and with where it runs.
#[tokio::test]
async fn reports_from_a_linked_machine_are_told_once_and_say_where_from() {
    use crate::services::topology::remote_dispatch::Kind as Sent;
    let root = tempfile::tempdir().unwrap();
    let juno = juno(json!({}));
    juno.open(false).await;
    let desk = Desk::with(juno, Fleet::default(), Some(root.path()));
    let entry = |note: &str| json!({"label":"Fix","sessionId":"far-1","cwd":"/there","note":note});
    let put = |reports: &Reports, seq: u64, kind: Sent, entry: Value| {
        reports
            .hear_from_afar("dispatch-1", "box", seq, kind, &entry)
            .unwrap();
    };
    put(&desk.reports, 1, Sent::Progress, entry("halfway"));
    let finished = json!({"label":"Fix","sessionId":"far-1","cwd":"/there","lastReply":"all done"});
    put(&desk.reports, 2, Sent::WorkerFinished, finished.clone());
    // Sent again: the acknowledgement was lost, or this hub was restarted.
    put(&desk.reports, 2, Sent::WorkerFinished, finished.clone());
    let again = Reports::open(Some(root.path().to_path_buf()));
    put(&again, 2, Sent::WorkerFinished, finished);
    desk.pass(3_000).await;
    let sent = std::mem::take(&mut *desk.sent.lock().unwrap());
    assert_eq!(sent.len(), 1, "{sent:?}");
    let text = &sent[0].1;
    assert!(
        text.contains("- Fix (on box) (session:far-1, cwd /there) — reports: halfway"),
        "{text}"
    );
    assert_eq!(text.matches("all done").count(), 1, "{text}");
    assert!(text.contains("pass hub"), "{text}");
    desk.pass(3_000).await;
    assert!(desk.sent.lock().unwrap().is_empty());
}

/// One that waits on someone there is asked for before it is told.
#[tokio::test]
async fn a_question_on_a_linked_machine_is_told_while_it_waits() {
    use crate::services::topology::remote_dispatch::Kind as Sent;
    let desk = Desk::new().await;
    let row = Arc::new(Mutex::new(Some(json!({"ambientState":"waiting_approval",
        "pendingApproval":{"toolName":"Bash","toolInput":{"command":"rm -r build"}}}))));
    let asked = row.clone();
    desk.reports.attach_afar(Arc::new(move |hub, id| {
        assert_eq!((hub.as_str(), id.as_str()), ("box", "far-1"));
        let row = asked.lock().unwrap().clone();
        Box::pin(async move { row.ok_or_else(|| anyhow!("the link is down")) })
    }));
    let waits = |seq: u64| {
        let entry = json!({"label":"Fix","sessionId":"far-1","blockedOn":"approval"});
        let put = desk
            .reports
            .hear_from_afar("dispatch-1", "box", seq, Sent::Blocked, &entry);
        put.unwrap();
    };
    waits(1);
    desk.pass(3_000).await;
    let text = desk.sent.lock().unwrap().pop().unwrap().1;
    assert!(
        text.contains("(on box) (session:far-1, approval)") && text.contains("rm -r build"),
        "{text}"
    );
    // Settled meanwhile.
    *row.lock().unwrap() = Some(json!({"ambientState":"thinking"}));
    waits(2);
    desk.pass(3_000).await;
    assert!(desk.sent.lock().unwrap().is_empty());
    // It cannot be asked: told as it was reported.
    *row.lock().unwrap() = None;
    waits(3);
    desk.pass(3_000).await;
    assert_eq!(desk.sent.lock().unwrap().len(), 1);
}
