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
                    Ok(serde_json::to_value(there.capabilities().await?)?)
                }
                methods::AGENTS_DISPATCH_PREPARE => there.prepare(peer(), stamped).await,
                methods::AGENTS_DISPATCH_REPLAY => {
                    there.replay(&peer(), serde_json::from_value(params)?).await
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
        two.origin.out_of_reach("box").await.unwrap();
        two.origin.out_of_reach("other").await.unwrap();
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
    two.origin.out_of_reach("box").await.unwrap();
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
    assert_eq!(*two.sink.forgot.lock().unwrap(), [session.clone()]);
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
