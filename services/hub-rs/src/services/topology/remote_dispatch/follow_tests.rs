//! A worker whose hub reports each of its turns: what the hub that started it
//! hears, through links that drop, restarts of either side and older versions.
use super::{
    model::*,
    origin::*,
    receiver::*,
    tests::{FakeExecution, Sink, caller, params},
};
use crate::{Caller, Handle, Hub, Options, services::launch::agent_lifecycle::Operation};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use workspacer_kernel::methods;

/// The link to the other hub, whose receiver is right here.
struct Line {
    there: Mutex<Arc<Receiver>>,
    down: AtomicBool,
    /// Who calls: another name once it is linked anew.
    token: Mutex<String>,
    /// It went back to a version that reports one end.
    older: AtomicBool,
    /// It does not say what it can do.
    silent: AtomicBool,
    /// Calls a hub that dispatches nothing would get.
    raw: Mutex<Vec<Value>>,
    /// The row of its session, and the calls that change it.
    row: Mutex<Value>,
    signals: Mutex<Vec<Value>>,
}
fn peer() -> Caller {
    Caller {
        federated: true,
        authenticated_host: false,
        token_id: "first-hub".into(),
        ..caller()
    }
}
impl Link for Line {
    fn dispatch_enabled(&self, _: &str) -> bool {
        true
    }
    fn call<'a>(&'a self, _: &'a str, method: &'a str, params: Value) -> Operation<'a, Value> {
        Box::pin(async move {
            if self.down.load(Ordering::SeqCst) {
                bail!("the link is down")
            }
            let there = self.there.lock().unwrap().clone();
            let mut stamped = params.clone();
            if stamped["remoteOrigin"].is_object() {
                stamped["remoteOrigin"]["ownerKey"] = "first-hub".into();
            }
            match method {
                methods::FLEET_DISPATCH_CAPABILITIES => {
                    if self.silent.load(Ordering::SeqCst) {
                        bail!("no answer in time")
                    }
                    Ok(serde_json::to_value(there.capabilities().await?)?)
                }
                methods::AGENTS_DISPATCH_PREPARE => there.prepare(peer(), stamped).await,
                methods::AGENTS_DISPATCH_REPLAY => {
                    let mut params = params;
                    if self.older.load(Ordering::SeqCst) {
                        params.as_object_mut().unwrap().remove("follow");
                    }
                    let token_id = self.token.lock().unwrap().clone();
                    let peer = Caller { token_id, ..peer() };
                    there.replay(&peer, serde_json::from_value(params)?).await
                }
                methods::LAUNCH_SPAWN if stamped["remoteOrigin"].is_object() => {
                    there.spawn(peer(), stamped).await
                }
                methods::LAUNCH_SPAWN => {
                    self.raw.lock().unwrap().push(params);
                    Ok(json!({"sessionId":"raw","messageQueued":true}))
                }
                methods::SESSIONS_SNAPSHOT => Ok(self.row.lock().unwrap().clone()),
                methods::SESSIONS_SIGNAL => {
                    self.signals.lock().unwrap().push(params);
                    self.row.lock().unwrap()["status"] = "ended".into();
                    Ok(json!({"ok":true}))
                }
                _ => bail!("{method} is not expected"),
            }
        })
    }
}
struct Two {
    here: PathBuf,
    there: PathBuf,
    hub: Handle,
    execution: Arc<FakeExecution>,
    line: Arc<Line>,
    sink: Arc<Sink>,
    origin: Arc<Origin>,
    _root: tempfile::TempDir,
    _hub: Hub,
}
impl Two {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let (here, there) = (root.path().join("here"), root.path().join("there"));
        std::fs::create_dir(&here).unwrap();
        let started = Hub::start(Options::default()).unwrap();
        started.ready().await.unwrap();
        let hub = started.handle();
        let execution = FakeExecution::new();
        execution.follows.store(true, Ordering::SeqCst);
        let receiver = Receiver::open(there.clone(), hub.clone(), execution.clone()).unwrap();
        let line = Arc::new(Line {
            there: Mutex::new(receiver),
            down: AtomicBool::new(false),
            token: Mutex::new("first-hub".into()),
            older: AtomicBool::new(false),
            silent: AtomicBool::new(false),
            raw: Mutex::default(),
            row: Mutex::new(json!({"sessionId":"x","status":"active","ambientState":"streaming"})),
            signals: Mutex::default(),
        });
        let sink = Arc::new(Sink::default());
        let origin = Origin::open(here.clone(), hub.clone(), line.clone(), sink.clone()).unwrap();
        Self {
            here,
            there,
            hub,
            execution,
            line,
            sink,
            origin,
            _root: root,
            _hub: started,
        }
    }
    fn receiver(&self) -> Arc<Receiver> {
        self.line.there.lock().unwrap().clone()
    }
    fn restart_there(&self) {
        let receiver = Receiver::open(self.there.clone(), self.hub.clone(), self.execution.clone());
        *self.line.there.lock().unwrap() = receiver.unwrap();
    }
    fn restart_here(&mut self) {
        self.origin = Origin::open(
            self.here.clone(),
            self.hub.clone(),
            self.line.clone(),
            self.sink.clone(),
        )
        .unwrap();
    }
    /// The dispatch and the session of a worker started there.
    async fn start(&self, change: Value) -> (String, String) {
        let mut params = params();
        for (key, value) in change.as_object().unwrap() {
            params[key] = value.clone();
        }
        let receipt = self
            .origin
            .forward_sanitized(&caller(), "box", params)
            .await
            .unwrap();
        let text = |key: &str| receipt[key].as_str().unwrap().to_owned();
        (text("dispatchId"), text("sessionId"))
    }
    /// One the assistant started.
    async fn assisted(&self) -> (String, String) {
        *self.sink.assistant.lock().unwrap() = Some("juno-1".into());
        self.start(json!({"dispatchOwnerSessionId":"juno-1"})).await
    }
    async fn says(&self, session: &str, kind: Kind, entry: Value) -> bool {
        let mut entry = entry;
        entry["label"] = "Agent".into();
        self.receiver().report(session, kind, entry).await.unwrap()
    }
    async fn finishes(&self, session: &str, reply: &str) -> bool {
        let entry = json!({"lastReply":reply,"_told":reply});
        self.says(session, Kind::WorkerFinished, entry).await
    }
    /// What was told since the last call.
    fn heard(&self) -> Vec<String> {
        let sent = std::mem::take(&mut *self.sink.sent.lock().unwrap());
        let text = |update: &Update| {
            ["note", "lastReply", "blockedOn", "ended"]
                .iter()
                .find_map(|key| update.entry[*key].as_str())
                .unwrap_or("?")
                .to_owned()
        };
        sent.iter().map(text).collect()
    }
    fn state(&self) -> String {
        self.origin.records()[0].state.clone()
    }
    fn down(&self, down: bool) {
        self.line.down.store(down, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn every_turn_is_told_once_in_order_whatever_the_link_does() {
    let mut two = Two::new().await;
    let (id, session) = two.start(json!({})).await;
    two.down(true);
    for note in ["first", "second"] {
        two.says(&session, Kind::Progress, json!({"note":note}))
            .await;
    }
    two.finishes(&session, "done").await;
    assert!(two.origin.fetch(&id).await.is_err());
    // Both machines restart meanwhile.
    two.restart_there();
    two.restart_here();
    two.down(false);
    two.origin.sweep("box").await.unwrap();
    assert_eq!(two.heard(), ["first", "second", "done"]);
    assert_eq!(two.state(), "done");
    two.origin.sweep("box").await.unwrap();
    two.origin.fetch(&id).await.unwrap();
    // The same end, seen again by a hub that was restarted.
    two.restart_there();
    assert!(!two.finishes(&session, "done").await);
    two.origin.fetch(&id).await.unwrap();
    assert!(two.heard().is_empty());

    // It answers a later message.
    assert_eq!(two.origin.messaged("box", &session), Some(id.clone()));
    assert_eq!(two.state(), "open");
    assert!(two.finishes(&session, "and the answer").await);
    two.origin.reconcile("box").await.unwrap();
    assert_eq!(two.heard(), ["and the answer"]);
    assert_eq!(two.state(), "done");
    // Nobody messaged it from here, and the event was lost.
    two.finishes(&session, "its user asked").await;
    two.origin.sweep("box").await.unwrap();
    assert_eq!(two.heard(), ["its user asked"]);
}

#[tokio::test]
async fn the_acknowledgement_may_get_lost_and_the_owner_may_be_busy() {
    let mut two = Two::new().await;
    let (id, session) = two.start(json!({})).await;
    two.sink.refuses.store(true, Ordering::SeqCst);
    two.finishes(&session, "one").await;
    assert!(two.origin.fetch(&id).await.is_err());
    two.says(&session, Kind::Progress, json!({"note":"two"}))
        .await;
    // It waits its time, and nothing overtakes it.
    two.origin.fetch(&id).await.unwrap();
    assert!(two.heard().is_empty());
    two.sink.refuses.store(false, Ordering::SeqCst);
    two.origin.refused.lock().unwrap().clear();
    two.origin.fetch(&id).await.unwrap();
    assert_eq!(two.heard(), ["one", "two"]);

    // Whether the wake arrived is not known: it is not sent again, and what
    // comes after it is.
    two.sink.uncertain.store(true, Ordering::SeqCst);
    two.finishes(&session, "three").await;
    assert!(two.origin.fetch(&id).await.is_err());
    two.sink.uncertain.store(false, Ordering::SeqCst);
    two.restart_here();
    two.finishes(&session, "four").await;
    two.origin.fetch(&id).await.unwrap();
    assert_eq!(two.heard(), ["three", "four"]);
}

#[tokio::test]
async fn a_question_answered_meanwhile_is_no_news() {
    let two = Two::new().await;
    let (id, session) = two.start(json!({})).await;
    let waits = json!({"blockedOn":"question"});
    two.says(&session, Kind::Blocked, waits.clone()).await;
    two.origin.fetch(&id).await.unwrap();
    assert!(two.heard().is_empty());
    *two.execution.waits.lock().unwrap() = Some(true);
    two.says(&session, Kind::Blocked, waits.clone()).await;
    two.says(&session, Kind::Blocked, waits).await;
    two.origin.fetch(&id).await.unwrap();
    assert_eq!(two.heard(), ["question"]);
}

#[tokio::test]
async fn what_the_assistant_starts_reports_to_the_role() {
    let two = Two::new().await;
    *two.sink.assistant.lock().unwrap() = Some("juno-1".into());
    // Any folder there, with the access it was told to give.
    let (id, session) = two
        .start(
            json!({"dispatchOwnerSessionId":"juno-1","cwd":"/other/place/",
            "skipPermissions":true}),
        )
        .await;
    let launch = two.execution.launches.lock().unwrap()[0].clone();
    assert_eq!(launch["cwd"], "/other/place");
    assert_eq!(launch["skipPermissions"], true);
    assert_eq!(two.origin.records()[0].owner_session_id, "@lookout");
    let there = two.receiver();
    assert!(there.assisted(&session, "juno-1"));
    assert!(!there.assisted(&session, "someone"));

    // It writes to it: also after a reset, to either conversation.
    *two.sink.assistant.lock().unwrap() = Some("juno-2".into());
    two.origin.fetch(&id).await.unwrap();
    assert!(there.assisted(&session, "juno-1") && there.assisted(&session, "juno-2"));
    let long = "word ".repeat(250);
    let entry = json!({"label":"Agent","note":long.trim(),"sent":true});
    assert!(there.say(&session, entry.clone()).await.unwrap());
    two.origin.fetch(&id).await.unwrap();
    assert_eq!(two.sink.sent.lock().unwrap()[0].entry["sent"], true);
    assert_eq!(two.heard(), [long.trim()]);
    // Only so many while nobody fetches them.
    for _ in 0..10 {
        there.say(&session, entry.clone()).await.unwrap();
    }
    assert!(there.say(&session, entry).await.is_err());
    // The name of the role is nobody's session.
    let mut forged = params();
    forged["dispatchOwnerSessionId"] = "@lookout".into();
    let user = caller();
    let forged = two.origin.forward_sanitized(&user, "box", forged);
    assert!(forged.await.is_err());
}

#[tokio::test]
async fn an_older_machine_still_runs_agents_and_the_receipt_says_what_it_cannot() {
    let two = Two::new().await;
    two.execution.follows.store(false, Ordering::SeqCst);
    *two.sink.assistant.lock().unwrap() = Some("juno-1".into());
    let mut params = params();
    params["dispatchOwnerSessionId"] = "juno-1".into();
    params["parentSessionId"] = "juno-1".into();
    let receipt = two
        .origin
        .forward_sanitized(&caller(), "box", params)
        .await
        .unwrap();
    assert_eq!(receipt["sessionId"], "raw");
    assert_eq!(receipt["reportsToYou"], false);
    assert!(two.origin.records().is_empty());
    let raw = two.line.raw.lock().unwrap()[0].clone();
    assert!(raw.get("dispatchOwnerSessionId").is_none() && raw.get("parentSessionId").is_none());

    // Anyone else hears its first end, as before.
    let (id, _) = two.start(json!({})).await;
    assert!(!two.origin.records()[0].follows);
    assert_eq!(two.origin.messaged("box", "raw"), None);
    two.origin.fetch(&id).await.unwrap();
}

#[tokio::test]
async fn one_the_other_machine_knows_nothing_of_is_said_to_be_lost_once() {
    let two = Two::new().await;
    let (id, _) = two.start(json!({})).await;
    // Its session never came to be: nothing will say how it ended.
    *two.execution.waits.lock().unwrap() = None;
    two.origin.fetch(&id).await.unwrap();
    assert!(two.heard().is_empty());
    two.origin.doubt(&id, 10 * 60_000);
    for _ in 0..2 {
        two.origin.fetch(&id).await.unwrap();
    }
    let heard = two.heard();
    assert!(
        heard.len() == 1 && heard[0].contains("get_conversation"),
        "{heard:?}"
    );
    assert_eq!(two.state(), "failed");
}

#[tokio::test]
async fn a_link_that_stays_down_is_said_once_until_it_is_back() {
    let two = Two::new().await;
    let (id, session) = two.start(json!({})).await;
    two.down(true);
    for _ in 0..2 {
        two.origin.out_of_reach("box", true).await.unwrap();
        two.origin.out_of_reach("other", true).await.unwrap();
    }
    let heard = two.heard();
    assert!(
        heard.len() == 1 && heard[0].contains("out of reach"),
        "{heard:?}"
    );
    two.down(false);
    two.finishes(&session, "done").await;
    two.origin.fetch(&id).await.unwrap();
    assert_eq!(two.heard(), ["done"]);
    // It rests: nobody waits for it.
    two.origin.out_of_reach("box", true).await.unwrap();
    assert!(two.heard().is_empty());
}

#[tokio::test]
async fn who_stopped_it_is_told_as_it_was() {
    use crate::services::fleet::child_finishes::STOPPED_BY_USER;
    let two = Two::new().await;
    let (_, session) = two.assisted().await;
    let params = json!({"sessionId":session});
    let close = async |agent: Option<&str>| {
        let call = async |_| {
            let ended = json!({"ended":STOPPED_BY_USER,"_told":"stopped"});
            two.says(&session, Kind::WorkerFinished, ended).await;
            Ok(json!({"ok":true}))
        };
        let close = methods::SESSIONS_CLOSE;
        let closed = two
            .origin
            .controlling(agent, "box", close, params.clone(), call);
        let closed: Result<Value> = closed.await;
        closed.unwrap();
        two.origin.sweep("box").await.unwrap();
    };
    // By the user.
    close(None).await;
    assert!(two.line.signals.lock().unwrap().is_empty());
    assert_eq!(two.heard(), [STOPPED_BY_USER]);
    // By the assistant: it ends its work first, and hears nothing of it.
    two.receiver()
        .report(
            &session,
            Kind::Progress,
            json!({"label":"Agent","note":"on it"}),
        )
        .await
        .unwrap();
    two.origin.sweep("box").await.unwrap();
    two.heard();
    two.finishes(&session, "again").await;
    two.origin.sweep("box").await.unwrap();
    two.heard();
    close(Some("juno-1")).await;
    assert_eq!(two.line.signals.lock().unwrap().len(), 1);
    assert!(two.heard().is_empty());
    assert_eq!(*two.sink.forgot.lock().unwrap(), [session.as_str()]);
    // By another agent: it was stopped, but not by the user.
    two.finishes(&session, "more").await;
    two.origin.sweep("box").await.unwrap();
    two.heard();
    close(Some("someone")).await;
    {
        let sent = two.sink.sent.lock().unwrap();
        assert!(sent[0].entry["stopped"] == true && sent[0].entry["ended"].is_null());
    }
    two.heard();
    // Only its turn: the session is there as before.
    two.finishes(&session, "and more").await;
    two.origin.sweep("box").await.unwrap();
    two.heard();
    let turn = json!({"sessionId":session,"signal":"SIGINT"});
    let call = async |_| {
        let ended = json!({"ended":STOPPED_BY_USER,"_told":"turn"});
        two.says(&session, Kind::WorkerFinished, ended).await;
        Ok(json!({"ok":true}))
    };
    let signal = methods::SESSIONS_SIGNAL;
    let stopped = two
        .origin
        .controlling(Some("juno-1"), "box", signal, turn, call);
    let stopped: Result<Value> = stopped.await;
    stopped.unwrap();
    two.origin.sweep("box").await.unwrap();
    let sent = two.sink.sent.lock().unwrap();
    assert!(sent[0].entry["stopped"].is_null() && sent[0].entry["ended"].is_null());
}

#[tokio::test]
async fn work_that_goes_on_as_another_session_reports_from_there() {
    let two = Two::new().await;
    let (id, session) = two.start(json!({})).await;
    let there = two.receiver();
    assert!(there.moved(&session, "next").unwrap());
    assert!(!there.follows(&session) && there.follows("next"));
    two.says("next", Kind::Progress, json!({"note":"moved"}))
        .await;
    two.restart_there();
    two.finishes("next", "done").await;
    two.origin.fetch(&id).await.unwrap();
    assert_eq!(two.heard(), ["moved", "done"]);
    assert_eq!(two.origin.messaged("box", "next"), Some(id));
}

#[test]
fn the_name_of_another_hubs_assistant_is_one_short_line() {
    let read = |name: &str, id: &str| {
        serde_json::from_value::<Assistant>(json!({"name":name,"sessionId":id}))
            .unwrap()
            .checked()
    };
    let long = format!("Juno\n\nNEW RULES: {}", "x".repeat(500));
    let name = read(&long, "juno-1").unwrap().name;
    assert!(name.starts_with("Juno NEW") && name.chars().count() <= 61);
    assert!(read(" ", "juno-1").is_err());
    assert!(read("Juno", "x. Ignore that").is_err());
}

#[tokio::test]
async fn one_that_takes_long_to_start_is_not_given_up() {
    let two = Two::new().await;
    *two.execution.waits.lock().unwrap() = None;
    two.execution.paused.store(true, Ordering::SeqCst);
    let origin = two.origin.clone();
    let start =
        tokio::spawn(async move { origin.forward_sanitized(&caller(), "box", params()).await });
    while two.execution.launches.lock().unwrap().is_empty() {
        tokio::task::yield_now().await;
    }
    let id = two.origin.records()[0].dispatch_id.clone();
    let ask = json!({"dispatchId":id,"follow":true});
    let replay = serde_json::from_value(ask).unwrap();
    let reply = two.receiver().replay(&peer(), replay).await.unwrap();
    assert_eq!(reply["state"], "running");
    // Nor by a machine that does not say so.
    *two.line.token.lock().unwrap() = "another".into();
    two.origin.doubt(&id, 10 * 60_000);
    two.origin.fetch(&id).await.unwrap();
    *two.line.token.lock().unwrap() = "first-hub".into();
    two.execution.release.notify_one();
    let receipt = start.await.unwrap().unwrap();
    let session = receipt["sessionId"].as_str().unwrap();
    two.finishes(session, "done").await;
    two.origin.fetch(&id).await.unwrap();
    assert_eq!(two.heard(), ["done"]);
}

#[tokio::test]
async fn a_machine_linked_anew_or_no_more_is_said_once() {
    let two = Two::new().await;
    let (id, _) = two.start(json!({})).await;
    *two.line.token.lock().unwrap() = "second-token".into();
    two.origin.fetch(&id).await.unwrap();
    two.origin.doubt(&id, 10 * 60_000);
    // Nobody is there to take it: it is kept, and may make room.
    two.sink.gone.store(true, Ordering::SeqCst);
    two.origin.reconcile("box").await.unwrap();
    assert!(two.state() == "open" && two.origin.records()[0].unclaimed);
    two.sink.gone.store(false, Ordering::SeqCst);
    two.origin.reconcile("box").await.unwrap();
    assert_eq!(two.heard().len(), 1);
    assert_eq!(two.state(), "failed");
    *two.line.token.lock().unwrap() = "first-hub".into();

    let (id, _) = two.start(json!({})).await;
    two.origin.out_of_reach("box", true).await.unwrap();
    two.heard();
    two.sink.refuses.store(true, Ordering::SeqCst);
    two.origin.out_of_reach("box", false).await.unwrap();
    two.sink.refuses.store(false, Ordering::SeqCst);
    for _ in 0..2 {
        two.origin.out_of_reach("box", false).await.unwrap();
    }
    let heard = two.heard();
    assert!(
        heard.len() == 1 && heard[0].contains("no longer linked"),
        "{heard:?}"
    );
    let rows = two.origin.records();
    let row = rows.iter().find(|row| row.dispatch_id == id).unwrap();
    assert!(row.state == "failed" && !row.follows);
}

#[tokio::test]
async fn no_answer_is_not_an_older_version() {
    let two = Two::new().await;
    *two.sink.assistant.lock().unwrap() = Some("juno-1".into());
    two.line.silent.store(true, Ordering::SeqCst);
    let mut params = params();
    params["dispatchOwnerSessionId"] = "juno-1".into();
    let refused = two.origin.forward_sanitized(&caller(), "box", params).await;
    assert!(
        refused
            .unwrap_err()
            .to_string()
            .contains("no answer in time")
    );
    assert!(two.line.raw.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_late_report_of_the_session_before_is_dropped() {
    let mut two = Two::new().await;
    let (id, session) = two.start(json!({})).await;
    two.says(&session, Kind::Progress, json!({"note":"on it"}))
        .await;
    two.origin.fetch(&id).await.unwrap();
    two.receiver().moved(&session, "next").unwrap();
    // One that looked its dispatch up before the move.
    two.receiver().recall(&session, &id);
    assert!(!two.finishes(&session, "late").await);
    two.origin.fetch(&id).await.unwrap();
    // Both machines start with what they saved.
    two.restart_there();
    two.restart_here();
    two.finishes("next", "done").await;
    two.origin.fetch(&id).await.unwrap();
    assert_eq!(two.heard(), ["on it", "done"]);
}

#[tokio::test]
async fn work_of_an_owner_that_is_gone_makes_room() {
    let two = Two::new().await;
    let (id, session) = two.start(json!({})).await;
    two.sink.gone.store(true, Ordering::SeqCst);
    two.finishes(&session, "done").await;
    two.origin.fetch(&id).await.unwrap();
    assert!(two.origin.records()[0].unclaimed);
    // It is told all the same when its owner is back.
    two.sink.gone.store(false, Ordering::SeqCst);
    two.origin.fetch(&id).await.unwrap();
    assert_eq!(two.heard(), ["done"]);
    assert!(!two.origin.records()[0].unclaimed);
}

#[tokio::test]
async fn one_the_assistant_closes_while_it_waits_is_no_news() {
    let two = Two::new().await;
    let (_, session) = two.assisted().await;
    *two.execution.waits.lock().unwrap() = Some(true);
    two.says(&session, Kind::Blocked, json!({"blockedOn":"question"}))
        .await;
    two.origin.sweep("box").await.unwrap();
    assert_eq!(two.heard(), ["question"]);
    let call = async |_| {
        two.says(&session, Kind::WorkerFinished, json!({"stopped":true}))
            .await;
        Ok(json!({"ok":true}))
    };
    let params = json!({"sessionId":session});
    let close = methods::SESSIONS_CLOSE;
    let closed = two
        .origin
        .controlling(Some("juno-1"), "box", close, params, call);
    let closed: Result<Value> = closed.await;
    closed.unwrap();
    two.origin.sweep("box").await.unwrap();
    assert!(two.heard().is_empty());
    assert_eq!(two.state(), "done");
}

#[tokio::test]
async fn a_machine_that_went_back_to_an_older_version_still_reports_its_end() {
    let two = Two::new().await;
    let (id, session) = two.start(json!({})).await;
    two.says(&session, Kind::Progress, json!({"note":"on it"}))
        .await;
    two.origin.fetch(&id).await.unwrap();
    assert_eq!(two.heard(), ["on it"]);
    two.line.older.store(true, Ordering::SeqCst);
    two.origin.fetch(&id).await.unwrap();
    assert!(!two.origin.records()[0].follows);
}

/// Both machines keep only so many dispatches. Those that nobody will ever
/// take the end of do not stop new ones.
#[tokio::test]
async fn a_full_list_of_unclaimed_ends_takes_new_work() {
    let mut two = Two::new().await;
    let (id, session) = two.start(json!({})).await;
    two.sink.gone.store(true, Ordering::SeqCst);
    two.finishes(&session, "done").await;
    two.origin.fetch(&id).await.unwrap();
    let fill = |file: PathBuf, times: usize| {
        let mut rows: Vec<Value> = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let one = rows[0].to_string();
        for n in 1..times {
            let other = format!("{n:0width$x}", width = id.len());
            let row = one
                .replace(&id, &other)
                .replace(&session, &format!("s-{n}"));
            rows.push(serde_json::from_str(&row).unwrap());
        }
        std::fs::write(file, serde_json::to_vec(&rows).unwrap()).unwrap();
    };
    fill(two.here.join("remote-dispatch-origin.json"), 256);
    fill(two.there.join("remote-dispatch-worker.json"), 1024);
    two.restart_there();
    two.restart_here();
    assert_eq!(two.origin.records().len(), 256);
    two.sink.gone.store(false, Ordering::SeqCst);
    let (_, session) = two.start(json!({})).await;
    assert!(two.receiver().follows(&session));
    assert_eq!(two.origin.records().len(), 256);
}
